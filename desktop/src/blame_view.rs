//! The Blame page: every line of one file beside the commit that last touched
//! it, and the details of the selected line's commit under the list.
//!
//! [`BlameState`] owns the subject, the request in flight and the lines; this
//! module draws them. The rows are read-only: a click selects the line, a
//! click on its id opens the commit in a window of its own, and the header
//! drives the options, the commits left out and the trail of subjects blamed
//! before. Nothing here names a revision or an option — the state layer turns
//! a step back into the request `pitui_git` runs.

use std::ops::Range;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla, Render, Stateful, Window, canvas,
    div, prelude::*, px, uniform_list,
};
use pitui_git::desktop::blame_ops::{Blame, BlameCommit, BlameLine};

use crate::blame_state::BlameState;
use crate::changes;
use crate::details;
use crate::state::Session;
use crate::theme;
use crate::workspace::Workspace;

/// How many commit chips the strip shows before it counts the rest.
const MAX_COMMIT_CHIPS: usize = 12;
/// The columns of one row, from the id to the number; the text takes the rest.
const COLUMN_OID: f32 = 78.0;
const COLUMN_AUTHOR: f32 = 140.0;
const COLUMN_DATE: f32 = 88.0;
const COLUMN_NUMBER: f32 = 56.0;
/// What a line that no commit owns yet shows instead of an id and an author.
const UNCOMMITTED_ID: &str = "00000000";
const UNCOMMITTED_AUTHOR: &str = "Not Committed Yet";
/// The mark behind the id of a line whose commit is a root commit.
const ROOT_MARK: &str = "^";
/// The monospace family of the ids: Menlo on macOS, Consolas elsewhere.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

pub(crate) fn render_blame_page(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let blame = session.blame();
    let body: AnyElement = match blame.blame() {
        Some(blamed) => split(view, session, window, cx, blamed).into_any_element(),
        None => match blame.running() {
            Some(request) => message_state(format!(
                "Reading the blame of {}…",
                request.subject.path.as_str()
            ))
            .into_any_element(),
            None if blame.failure().is_none() => {
                message_state("No file is blamed.".to_owned()).into_any_element()
            }
            None => div().flex_1().into_any_element(),
        },
    };
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(header(blame, cx))
        .children(blame.notice().map(|notice| strip(theme::hint(notice))))
        .children(blame.failure().map(failure_strip))
        // A blame asked again keeps the lines on screen; the strip says why
        // they are about to change.
        .children(
            blame
                .running()
                .filter(|_| blame.blame().is_some())
                .map(|request| {
                    strip(theme::hint(format!(
                        "Reading the blame of {}…",
                        request.subject.path.as_str()
                    )))
                }),
        )
        .children((!blame.commits().is_empty()).then(|| commit_chips(blame, cx)))
        .child(body)
}

// --- the labels -----------------------------------------------------------

/// The strip's title; a page with no subject yet is named plainly.
fn title_text(title: Option<String>) -> String {
    title.unwrap_or_else(|| "Blame".to_owned())
}

/// The date of an author time in the author's own offset: its first ten
/// characters, `2026-12-26` out of `2026-12-26T13:18:26+08:00`.
fn date_part(time: &str) -> String {
    time.chars().take(10).collect()
}

/// The id a line shows: its commit's, or the all-zero one of a line the
/// working tree holds and no commit does yet.
fn id_label(commit: Option<&BlameCommit>) -> &str {
    commit.map_or(UNCOMMITTED_ID, |commit| commit.short.as_str())
}

/// The author a line shows, the working tree's own when the line is not
/// committed yet.
fn author_label(commit: Option<&BlameCommit>) -> &str {
    commit.map_or(UNCOMMITTED_AUTHOR, |commit| commit.author.as_str())
}

/// The button of the commits left out: what it invites while none is out, and
/// how many are once they are.
fn ignore_label(ignored: usize) -> String {
    match ignored {
        0 => "Ignore Commit".to_owned(),
        1 => "Ignoring 1 commit".to_owned(),
        ignored => format!("Ignoring {ignored} commits"),
    }
}

/// One chip's line: the id, the author and how much of the file the commit
/// holds.
fn chip_label(commit: &BlameCommit) -> String {
    format!(
        "{} {} \u{b7} {} line{}",
        commit.short,
        commit.author,
        commit.lines,
        if commit.lines == 1 { "" } else { "s" }
    )
}

/// How many commits the strip hides behind its last chip.
fn more_chips(total: usize) -> usize {
    total.saturating_sub(MAX_COMMIT_CHIPS)
}

/// Whether the group of lines at each index takes the first tint, counted
/// from the top: the tints alternate at every group of one commit, so two
/// neighbors never read as one stretch.
fn group_tints(lines: &[BlameLine], range: Range<usize>) -> Vec<bool> {
    let mut tints = Vec::with_capacity(range.len());
    let mut even = true;
    for index in 0..range.end.min(lines.len()) {
        if index > 0 && lines[index - 1].commit != lines[index].commit {
            even = !even;
        }
        if index >= range.start {
            tints.push(even);
        }
    }
    tints
}

/// The background of one commit group: the surface, or the surface blended a
/// step toward the hover grey, so the two read apart without shouting.
fn group_tint(even: bool) -> Hsla {
    if even {
        theme::surface()
    } else {
        theme::surface().blend(theme::hover().opacity(0.45))
    }
}

// --- the header -----------------------------------------------------------

/// The strip above the page: the subject blamed, the trail's arrows, the
/// options, the commits left out, and the way out.
fn header(blame: &BlameState, cx: &Context<Workspace>) -> Div {
    let whitespace = blame.ignore_whitespace();
    let movement = blame.detect_movement();
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .py_1()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .line_height(px(17.0))
                .text_color(theme::text())
                .child(title_text(blame.title())),
        )
        .child(nav_button(
            "blame-back",
            "\u{2039}",
            blame.can_go_back(),
            cx.listener(|view, _, _, cx| view.blame_back(cx)),
        ))
        .child(nav_button(
            "blame-forward",
            "\u{203a}",
            blame.can_go_forward(),
            cx.listener(|view, _, _, cx| view.blame_forward(cx)),
        ))
        .child(theme::button(
            "blame-older",
            "Older",
            false,
            cx.listener(|view, _, _, cx| view.blame_older(cx)),
        ))
        .child(changes::toggle(
            "blame-ignore-whitespace",
            "Ignore Whitespace",
            whitespace,
            cx.listener(move |view, _, _, cx| view.set_blame_ignore_whitespace(!whitespace, cx)),
        ))
        .child(changes::toggle(
            "blame-detect-movement",
            "Detect Movement",
            movement,
            cx.listener(move |view, _, _, cx| view.set_blame_detect_movement(!movement, cx)),
        ))
        .child(ignore_button(
            blame.selected_commit().is_some(),
            ignore_label(blame.ignored().len()),
            cx.listener(|view, _, _, cx| view.toggle_blame_ignore(cx)),
        ))
        .child(theme::tab_button(
            "blame-close",
            "\u{d7}",
            cx.listener(|view, _, window, cx| view.close_page(window, cx)),
        ))
}

/// One arrow of the trail. An arrow with nowhere to go keeps its place, faint
/// and deaf, so the strip does not shift as the trail grows.
fn nav_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    if enabled {
        theme::tab_button(id, label, on_click)
    } else {
        theme::tab_button(id, label, |_, _, _| {})
            .text_color(theme::text_faint())
            .cursor_default()
    }
}

/// The button that leaves the selected line's commit out of the blame, or
/// takes it back in. Without a selected line there is nothing to leave out,
/// and the button is faint.
fn ignore_button(
    selected: bool,
    label: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    if selected {
        theme::button("blame-ignore-commit", label, false, on_click)
    } else {
        theme::button("blame-ignore-commit", label, false, |_, _, _| {})
            .text_color(theme::text_faint())
            .cursor_default()
    }
}

// --- the chips ------------------------------------------------------------

/// The commits behind the lines, newest first: one chip each, the selected
/// line's commit lit, and the rest counted when there are too many to show.
/// The strip scrolls sideways, so many commits never push the rows away.
fn commit_chips(blame: &BlameState, cx: &Context<Workspace>) -> Stateful<Div> {
    let commits = blame.commits();
    let selected = blame.selected_commit().map(|commit| commit.oid.clone());
    div()
        .id("blame-commits")
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .py_1()
        .overflow_x_scroll()
        .children(
            commits
                .iter()
                .take(MAX_COMMIT_CHIPS)
                .enumerate()
                .map(|(position, commit)| {
                    chip(position, commit, selected.as_ref() == Some(&commit.oid), cx)
                }),
        )
        .children(
            (commits.len() > MAX_COMMIT_CHIPS)
                .then(|| theme::hint(format!("+{} more", more_chips(commits.len()))).flex_none()),
        )
}

/// One commit of the strip, a click away from its first line.
fn chip(
    position: usize,
    commit: &BlameCommit,
    selected: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    div()
        .id(("blame-commit", position))
        .flex_none()
        .h(px(20.0))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(10.0))
        .text_size(px(10.5))
        .line_height(px(13.0))
        .whitespace_nowrap()
        .cursor_pointer()
        .map(|this| {
            if selected {
                this.bg(theme::selection())
                    .text_color(theme::accent())
                    .font_weight(FontWeight::MEDIUM)
            } else {
                this.bg(theme::chip()).text_color(theme::text_muted())
            }
        })
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, _, _, cx| view.select_blame_commit(position, cx)))
        .child(chip_label(commit))
}

// --- the body -------------------------------------------------------------

/// The lines of the file, and below them the details of the selected line's
/// commit while they have their place.
fn split(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
    blamed: &Blame,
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
        .child(lines(view, blamed, cx));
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

/// The rows of the file, tracking the focus the arrows need and the scroll
/// the selection reveals itself with.
fn lines(view: &Workspace, blamed: &Blame, cx: &Context<Workspace>) -> Div {
    let scroll = view.blame_scroll_handle();
    let count = blamed.lines.len();
    div()
        .key_context("BlameList")
        .track_focus(&view.results_focus())
        .flex_1()
        .min_h(px(0.0))
        .relative()
        .child(
            uniform_list(
                "blame-lines",
                count,
                cx.processor(move |view, range: Range<usize>, _window, cx| {
                    let Some(session) = view.session(cx) else {
                        return Vec::new();
                    };
                    let blame = session.blame();
                    let Some(blamed) = blame.blame() else {
                        return Vec::new();
                    };
                    let selected = blame.selected();
                    let email = session.user_email();
                    let start = range.start;
                    let tints = group_tints(&blamed.lines, range);
                    let mut rows: Vec<Stateful<Div>> = Vec::with_capacity(tints.len());
                    for (offset, index) in (start..start + tints.len()).enumerate() {
                        let Some(line) = blamed.lines.get(index) else {
                            continue;
                        };
                        let commit = line.commit.and_then(|at| blamed.commits.get(at));
                        let own = email.is_some_and(|email| {
                            commit.is_some_and(|commit| {
                                commit.author_email.eq_ignore_ascii_case(email)
                            })
                        });
                        rows.push(line_row(
                            index,
                            line,
                            commit,
                            group_tint(tints[offset]),
                            selected == Some(index),
                            own,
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

/// One line of the file with the commit behind it; the selected row alone
/// wears the selection over its group's tint.
fn line_row(
    index: usize,
    line: &BlameLine,
    commit: Option<&BlameCommit>,
    tint: Hsla,
    selected: bool,
    own: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    div()
        .id(("blame-line", index))
        .h(px(theme::ROW_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .bg(tint)
        .when(selected, |this| this.bg(theme::selection()))
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, _, _, cx| view.select_blame_index(Some(index), cx)))
        .child(id_cell(index, line, commit, cx))
        .child(author_cell(commit, own))
        .child(date_cell(commit))
        .child(number_cell(line.number))
        .child(text_cell(&line.text))
}

/// The short id of the line's commit, with the commit's subject on hover and
/// the root mark behind it. A line not committed yet shows the all-zero id; a
/// click opens the commit in a window of its own.
fn id_cell(
    index: usize,
    line: &BlameLine,
    commit: Option<&BlameCommit>,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let subject = commit.map(|commit| commit.subject.clone());
    div()
        .id(("blame-line-id", index))
        .flex_none()
        .w(px(COLUMN_OID))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_0p5()
        .font_family(MONO.to_string())
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .children(line.boundary.then_some(ROOT_MARK))
        .when_some(subject, |this, subject| {
            this.tooltip(move |_, cx| {
                cx.new(|_| SubjectTooltip {
                    subject: subject.clone(),
                })
                .into()
            })
        })
        .on_click(cx.listener(move |view, _, _, cx| {
            view.select_blame_index(Some(index), cx);
            view.open_review(cx);
            cx.stop_propagation();
        }))
        .child(id_label(commit).to_string())
}

/// The commit's author, the user's own in the accent, as the other lists
/// draw them.
fn author_cell(commit: Option<&BlameCommit>, own: bool) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_AUTHOR))
        .pr_2()
        .truncate()
        .text_size(px(11.0))
        .map(|this| {
            if own {
                this.font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::accent())
            } else {
                this.text_color(theme::text_muted())
            }
        })
        .child(author_label(commit).to_string())
}

fn date_cell(commit: Option<&BlameCommit>) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_DATE))
        .pr_1()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(commit.map_or_else(String::new, |commit| date_part(&commit.time)))
}

/// The line's number in the file, on the right so the text starts on one edge
/// whatever the file holds.
fn number_cell(number: u32) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_NUMBER))
        .pr_2()
        .flex()
        .justify_end()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(number.to_string())
}

/// The line itself, one line: long lines clip instead of wrapping, so the
/// rows keep their height and the list its count.
fn text_cell(text: &str) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .whitespace_nowrap()
        .overflow_hidden()
        .text_size(px(12.0))
        .text_color(theme::text())
        .child(text.to_string())
}

/// The subject of a line's commit, floating over its id: the row has no room
/// for it, and a truncated id says little about what the commit did.
struct SubjectTooltip {
    subject: String,
}

impl Render for SubjectTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(480.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(theme::border())
            .bg(theme::topbar())
            .shadow_md()
            .px_2()
            .py_1()
            .text_size(px(11.0))
            .line_height(px(15.0))
            .text_color(theme::text())
            .child(self.subject.clone())
    }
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

/// Why the last blame was refused, until the next one replaces it.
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
        .child(theme::caption("COULD NOT BLAME").text_color(theme::danger()))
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

/// The page's one sentence where the rows would be.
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
    use pitui_core::CommitHash;

    fn commit(oid: &str, author: &str, lines: u32) -> BlameCommit {
        BlameCommit {
            oid: CommitHash(oid.to_string()),
            short: oid[..8].to_string(),
            subject: format!("Add {author}'s work"),
            author: author.to_string(),
            author_email: "ada@example.invalid".to_string(),
            time: "2026-12-26T13:18:26+08:00".to_string(),
            boundary: false,
            lines,
        }
    }

    fn line(number: u32, commit: Option<usize>) -> BlameLine {
        BlameLine {
            number,
            text: format!("line {number}"),
            commit,
            boundary: false,
            previous: None,
        }
    }

    // --- the labels ---

    #[test]
    fn a_page_without_a_subject_is_named_plainly() {
        assert_eq!(title_text(None), "Blame");
        assert_eq!(
            title_text(Some("Blame of src/a.rs at abcd1234".to_owned())),
            "Blame of src/a.rs at abcd1234"
        );
    }

    #[test]
    fn the_date_is_the_first_ten_characters_of_the_time() {
        assert_eq!(date_part("2026-12-26T13:18:26+08:00"), "2026-12-26");
        assert_eq!(date_part(""), "");
    }

    #[test]
    fn an_uncommitted_line_names_the_working_tree() {
        let committed = commit("1111111111111111", "Ada Lovelace", 2);
        assert_eq!(author_label(Some(&committed)), "Ada Lovelace");
        assert_eq!(author_label(None), UNCOMMITTED_AUTHOR);
        assert_eq!(id_label(Some(&committed)), "11111111");
        assert_eq!(id_label(None), UNCOMMITTED_ID);
    }

    // --- the chips ---

    #[test]
    fn the_chips_count_what_the_strip_hides() {
        assert_eq!(more_chips(MAX_COMMIT_CHIPS), 0);
        assert_eq!(more_chips(MAX_COMMIT_CHIPS + 5), 5);
        assert_eq!(more_chips(0), 0);
    }

    #[test]
    fn a_chip_says_who_wrote_the_lines_and_how_many() {
        assert_eq!(
            chip_label(&commit("1111111111111111", "Ada Lovelace", 1)),
            "11111111 Ada Lovelace \u{b7} 1 line"
        );
        assert_eq!(
            chip_label(&commit("2222222222222222", "Grace Hopper", 9)),
            "22222222 Grace Hopper \u{b7} 9 lines"
        );
    }

    #[test]
    fn the_ignore_button_counts_what_is_left_out() {
        assert_eq!(ignore_label(0), "Ignore Commit");
        assert_eq!(ignore_label(1), "Ignoring 1 commit");
        assert_eq!(ignore_label(2), "Ignoring 2 commits");
    }

    // --- the tints ---

    #[test]
    fn neighboring_groups_take_turns_at_the_tints() {
        let lines = vec![
            line(1, Some(0)),
            line(2, Some(0)),
            line(3, Some(1)),
            line(4, None),
        ];
        assert_eq!(group_tints(&lines, 0..4), [true, true, false, true]);
        assert_eq!(group_tints(&lines, 2..4), [false, true]);
        assert!(group_tints(&lines, 4..9).is_empty());
    }
}
