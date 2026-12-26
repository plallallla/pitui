//! History pane: column heads, the virtualized commit list with its lane
//! gutter, and the details of the selected commit.

use std::collections::HashSet;
use std::ops::Range;
use std::time::SystemTime;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, FontWeight, Hsla, MouseButton,
    MouseDownEvent, SharedString, Stateful, Window, canvas, div, prelude::*, px, rgb, size,
    uniform_list,
};
use pitui_core::{CommitHash, EdgeKind, GraphRow, TrackId};
use pitui_git::desktop::{
    HistoryRow,
    bisect_ops::{BisectCommit, BisectState},
    reflog_ops::ReflogEntry,
};

use crate::details;
use crate::state::{self, Session};
use crate::theme;
use crate::workspace::Workspace;

const COLUMN_REFS: f32 = 132.0;
const COLUMN_OID: f32 = 76.0;
const COLUMN_AUTHOR: f32 = 140.0;
const COLUMN_DATE: f32 = 104.0;
/// Trailing column that names the ends of a comparison, wide enough for
/// `▶ target` at the badge's 10px.
const COLUMN_END: f32 = 56.0;
/// Trailing column that names the marks of a bisect in progress, wide enough
/// for `first bad` at the badge's 10px.
const COLUMN_BISECT: f32 = 60.0;
/// `HEAD@{N}` of a reflog row, wide enough for four digits at 11.5px.
const COLUMN_SELECTOR: f32 = 80.0;
const MAX_REF_BADGES: usize = 2;
/// Share of the column a held preview covers while the details pane is closed.
const PREVIEW_SHARE: f32 = 0.45;
const LINE_WIDTH: f32 = 2.0;
const DOT_SIZE: f32 = 6.0;
/// Merges draw a larger dot, so a hollow ring still leaves a visible hole.
const MERGE_DOT_SIZE: f32 = 8.0;
/// Thickness of the ring a folded merge leaves around its hole.
const RING_WIDTH: f32 = 1.5;
const CONDITION_BAR_HEIGHT: f32 = 24.0;

/// Lane geometry shared by every row of one frame.
#[derive(Clone, Copy)]
struct Gutter {
    /// Lane columns drawn; commits in higher lanes share the last one.
    lanes: usize,
    width: f32,
}

impl Gutter {
    fn new(lane_count: usize) -> Self {
        let lanes = lane_count.clamp(1, theme::MAX_LANES);
        Self {
            lanes,
            width: lanes as f32 * theme::LANE_WIDTH + 6.0,
        }
    }

    /// Center of `lane`, or of the last column once lanes overflow.
    fn x(&self, lane: usize) -> f32 {
        lane.min(self.lanes - 1) as f32 * theme::LANE_WIDTH + theme::LANE_WIDTH / 2.0
    }
}

pub(crate) fn render_history(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let column_bounds = view.column_bounds_cell();
    let gutter = Gutter::new(session.lane_count());
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        // The column head spans the column, so its bounds tell the width the
        // layout decision needs, one frame after the window was resized.
        .on_children_prepainted(move |bounds, _window, _cx| {
            if let Some(head) = bounds.first() {
                column_bounds.set(Some(Bounds {
                    origin: head.origin,
                    size: size(head.size.width, px(0.0)),
                }));
            }
        })
        .child(if session.reflog_open() {
            render_reflog_columns()
        } else {
            render_columns(
                gutter.width,
                session.compare_ends().is_some(),
                session.bisect().is_some(),
            )
        })
        .children(render_conditions(session, cx))
        // The reflog is listed over an empty history too: it names where HEAD
        // has been, whatever the log holds.
        .child(if session.reflog_open() || !session.history().is_empty() {
            split_pane(view, session, gutter, window, cx)
        } else {
            empty_history(session).into_any_element()
        })
}

/// The commit list and, while the details have their place, the splitter and
/// the details below or beside it. A held preview overlays the list instead
/// when the pane is closed, so the list does not reflow under the pointer.
fn split_pane(
    view: &Workspace,
    session: &Session,
    gutter: Gutter,
    window: &Window,
    cx: &Context<Workspace>,
) -> AnyElement {
    let width = view
        .column_bounds()
        .map_or(0.0, |bounds| f32::from(bounds.size.width));
    let side_by_side = session.layout().side_by_side(width);
    let open = session.details_open();
    let ratio = session.details_ratio() as f32;
    let split_bounds = view.split_bounds_cell();
    let list = div()
        .track_focus(&view.list_focus())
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
        .child(if session.reflog_open() {
            render_reflog_list(view, session, cx)
        } else {
            render_list(view, session, gutter, cx)
        })
        // The reflog is read whole, so there is no page to ask for.
        .when(!session.reflog_open(), |this| {
            this.children(
                session
                    .has_more()
                    .then(|| render_load_more(session.is_paging(), cx)),
            )
        })
        .when(session.previewing() && !open, |this| {
            this.child(preview_overlay(view, window, cx))
        });
    div()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex()
        .when(side_by_side, |this| this.flex_row())
        .when(!side_by_side, |this| this.flex_col())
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
            this.child(details::render_divider(view, !side_by_side, cx))
                .child(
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

fn preview_overlay(view: &Workspace, window: &Window, cx: &Context<Workspace>) -> Div {
    let height = view
        .split_bounds()
        .map_or(0.0, |bounds| f32::from(bounds.size.height) * PREVIEW_SHARE)
        .max(160.0);
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(px(height))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_t_1()
        .border_color(theme::border())
        .shadow_md()
        .child(details::render_details(view, window, cx))
}

/// The thin strip above the list that names every active condition — the
/// reflog, a range of rows, a limited scope, first-parent mode, folded merges
/// — with the control that clears it, where one clears it.
fn render_conditions(session: &Session, cx: &Context<Workspace>) -> Option<Div> {
    let mut chips: Vec<AnyElement> = Vec::new();
    if session.reflog_open() {
        chips.push(
            condition_chip(
                "Reflog of HEAD",
                "clear-reflog",
                cx.listener(|view, _, _window, cx| view.toggle_reflog(cx)),
            )
            .into_any_element(),
        );
    } else if let Some(label) = selected_text(session.selected_commit_count()) {
        // No `×`: a plain click on any row is what ends the range.
        chips.push(theme::badge(label, theme::accent(), theme::surface()).into_any_element());
    }
    if let Some(scope) = session.scope() {
        chips.push(
            condition_chip(
                format!("Showing only {}", scope_names(scope)),
                "clear-scope",
                cx.listener(|view, _, _window, cx| view.set_scope(None, cx)),
            )
            .into_any_element(),
        );
    }
    if session.first_parent() {
        chips.push(
            condition_chip(
                "First parent only",
                "clear-first-parent",
                cx.listener(|view, _, _window, cx| view.toggle_first_parent(cx)),
            )
            .into_any_element(),
        );
    }
    let hidden = session.hidden_count();
    if hidden > 0 {
        chips.push(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(theme::badge(
                    format!(
                        "{} commit{} folded",
                        hidden,
                        if hidden == 1 { "" } else { "s" }
                    ),
                    theme::text_muted(),
                    theme::surface(),
                ))
                .child(condition_button(
                    "unfold-all",
                    "Unfold all",
                    cx.listener(|view, _, window, cx| view.unfold_all(window, cx)),
                ))
                .into_any_element(),
        );
    }
    if chips.is_empty() {
        return None;
    }
    Some(
        div()
            .flex_none()
            .h(px(CONDITION_BAR_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .bg(theme::notice_soft())
            .border_b_1()
            .border_color(theme::border())
            .children(chips),
    )
}

/// One removable condition: its label plus the `×` that clears it.
fn condition_chip(
    label: impl Into<SharedString>,
    id: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .child(theme::badge(label, theme::accent(), theme::surface()))
        .child(theme::tab_button(id, "×", on_click))
}

/// Compact 18px button of the condition bar; `theme::button` is 26px tall and
/// would not fit the 24px strip.
fn condition_button(
    id: &'static str,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(18.0))
        .px_2()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .border_color(theme::border())
        .bg(theme::surface())
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .text_size(px(10.5))
        .line_height(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text())
        .on_click(on_click)
        .child(label.into())
}

/// What the strip says of a selection wider than one row. A single row is the
/// ordinary selection and gets no words.
fn selected_text(count: usize) -> Option<String> {
    (count > 1).then(|| format!("{count} commits selected"))
}

/// Scope entries as a reader would spell them: `refs/heads/main` becomes `main`
/// and a full object id is shortened to its first seven characters.
fn scope_names(scope: &[String]) -> String {
    scope
        .iter()
        .map(|entry| {
            if is_object_id(entry) {
                entry.chars().take(7).collect()
            } else {
                entry.rsplit('/').next().unwrap_or(entry).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_object_id(entry: &str) -> bool {
    matches!(entry.len(), 40 | 64) && entry.chars().all(|character| character.is_ascii_hexdigit())
}

/// Shown when the snapshot landed without a single commit: an unborn branch and
/// a detached checkout get their own explanation.
fn empty_history(session: &Session) -> Div {
    let (title, message) = if session.is_unborn() {
        (
            "No commits yet",
            "The current branch has no commits. History appears after the first commit.",
        )
    } else if session.is_detached() {
        (
            "No commits found",
            "HEAD is detached and Git reported no commits for this snapshot.",
        )
    } else {
        (
            "No commits found",
            "Git reported no commits for this repository.",
        )
    };
    placeholder(Some(title), message)
}

/// The middle of the list area when there is nothing to list: a title over a
/// line of explanation, or the line alone while a reading is still to land.
fn placeholder(title: Option<&str>, message: &str) -> Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .children(title.map(|title| {
            div()
                .text_size(px(13.0))
                .text_color(theme::text())
                .child(title.to_string())
        }))
        .child(theme::hint(message.to_string()))
}

/// The frame of the strip over the list that names the columns.
fn column_head() -> Div {
    div()
        .flex_none()
        .h(px(22.0))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .bg(theme::topbar())
        .border_b_1()
        .border_color(theme::border())
}

fn render_columns(gutter: f32, comparing: bool, bisecting: bool) -> Div {
    column_head()
        .child(div().flex_none().w(px(gutter)))
        .child(theme::caption("MESSAGE").flex_1().min_w(px(0.0)))
        .child(theme::caption("REFS").flex_none().w(px(COLUMN_REFS)))
        .child(theme::caption("COMMIT").flex_none().w(px(COLUMN_OID)))
        .child(theme::caption("AUTHOR").flex_none().w(px(COLUMN_AUTHOR)))
        .child(theme::caption("DATE").flex_none().w(px(COLUMN_DATE)))
        .when(comparing, |this| {
            this.child(theme::caption("").flex_none().w(px(COLUMN_END)))
        })
        .when(bisecting, |this| {
            this.child(theme::caption("BISECT").flex_none().w(px(COLUMN_BISECT)))
        })
}

/// Column heads of the reflog: the entry's name, what moved HEAD there, the
/// commit it names and when. No gutter: the entries are one line, not a graph.
fn render_reflog_columns() -> Div {
    column_head()
        .child(
            theme::caption("SELECTOR")
                .flex_none()
                .w(px(COLUMN_SELECTOR)),
        )
        .child(theme::caption("DESCRIPTION").flex_1().min_w(px(0.0)))
        .child(theme::caption("COMMIT").flex_none().w(px(COLUMN_OID)))
        .child(theme::caption("DATE").flex_none().w(px(COLUMN_DATE)))
}

fn render_list(
    view: &Workspace,
    session: &Session,
    gutter: Gutter,
    cx: &Context<Workspace>,
) -> Div {
    let scroll = view.scroll_handle(cx);
    // One row per commit on screen; rows folded under a merge are absent, so
    // every position has to be mapped back to its history index.
    let count = session.visible().len();
    div().flex_1().min_h(px(0.0)).relative().child(
        uniform_list(
            "history",
            count,
            cx.processor(move |view, range: Range<usize>, _window, cx| {
                let Some(session) = view.session(cx) else {
                    return Vec::new();
                };
                let head = session.head_oid().cloned();
                let selected = session.selected_index();
                // The rows a shift-click range covers read as one block with
                // the row selected, since they are what a pick would take.
                let selection = session.selection_positions();
                let ends = session.compare_ends();
                // A bisect in progress tints its suspects and names its ends;
                // the suspects are looked up by id, once per range drawn.
                let bisect = session.bisect();
                let suspects: HashSet<&str> = bisect
                    .map(|_| {
                        session
                            .bisect_regions()
                            .suspects
                            .iter()
                            .map(String::as_str)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut rows: Vec<Stateful<Div>> =
                    Vec::with_capacity(range.end.saturating_sub(range.start));
                for position in range {
                    let Some(index) = session.visible().get(position).copied() else {
                        continue;
                    };
                    let Some(row) = session.history().get(index) else {
                        continue;
                    };
                    let Some(graph) = session.graph().get(index) else {
                        continue;
                    };
                    let stash = session
                        .is_stash_row(&row.oid)
                        .then(|| session.stash(&row.oid))
                        .flatten()
                        .map(|stash| stash.selector.clone());
                    rows.push(commit_row(
                        position,
                        index,
                        row.clone(),
                        graph,
                        selected == Some(index)
                            || selection.is_some_and(|(lo, hi)| (lo..=hi).contains(&position)),
                        head.as_ref() == Some(&row.oid),
                        session.is_merge(index),
                        session.is_collapsed(index),
                        gutter,
                        stash,
                        end_role(session, index),
                        ends.is_some(),
                        Bisect {
                            running: bisect.is_some(),
                            suspect: suspects.contains(row.oid.0.as_str()),
                            mark: mark_of(bisect, &row.oid),
                        },
                        session.is_own_commit(index),
                        session.has_body(index),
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

/// The reflog of `HEAD` where the history would be: one row per place HEAD
/// was, newest first. It is read whole, so there is no page to ask for, and a
/// reading that failed keeps the rows of the one before and says why under
/// them.
fn render_reflog_list(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    let scroll = view.scroll_handle(cx);
    // No list has landed yet: the reading was asked for when the view opened.
    let Some(list) = session.reflog() else {
        return placeholder(None, "Reading the reflog…");
    };
    let count = list.entries.len();
    let loading = list.loading;
    let limit = list.limit;
    let problem = list.problem.clone();
    let rows = div().flex_1().min_h(px(0.0)).relative().child(
        uniform_list(
            "reflog",
            count,
            cx.processor(move |view, range: Range<usize>, _window, cx| {
                let Some(session) = view.session(cx) else {
                    return Vec::new();
                };
                let Some(list) = session.reflog() else {
                    return Vec::new();
                };
                let selected = session.reflog_selected();
                let mut rows: Vec<Stateful<Div>> =
                    Vec::with_capacity(range.end.saturating_sub(range.start));
                for index in range {
                    let Some(entry) = list.entries.get(index) else {
                        continue;
                    };
                    rows.push(reflog_row(index, entry, selected == Some(index), cx));
                }
                rows
            }),
        )
        .size_full()
        .track_scroll(&scroll),
    );
    div()
        .flex_1()
        .min_h(px(0.0))
        .relative()
        .flex()
        .flex_col()
        .child(if loading && count == 0 {
            placeholder(None, "Reading the reflog…").into_any_element()
        } else if !loading && problem.is_none() && count == 0 {
            placeholder(
                Some("The reflog of HEAD is empty"),
                "Git kept no record of where HEAD has been: the reflog is off, expired, or the branch has no commit yet.",
            )
            .into_any_element()
        } else {
            rows.into_any_element()
        })
        // One line under the rows; a failure is the more pressing of the two.
        .children(match problem {
            Some(problem) => Some(reflog_strip(problem, true)),
            None => (count > 0 && count >= limit)
                .then(|| reflog_strip(format!("Showing the newest {limit} entries"), false)),
        })
}

/// One entry of the reflog. Its index is the position the state layer selects
/// by and the one the menu speaks while the reflog is listed.
fn reflog_row(
    index: usize,
    entry: &ReflogEntry,
    selected: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    div()
        .id(index)
        .h(px(theme::ROW_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .map(|this| {
            if selected {
                this.bg(theme::selection())
            } else {
                this.hover(|style| style.bg(theme::hover()))
            }
        })
        .on_click(cx.listener(move |view, _, _window, cx| {
            view.select_reflog(Some(index), cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                view.select_reflog(Some(index), cx);
                view.open_commit_menu(index, event.position, cx);
            }),
        )
        .when(cfg!(target_os = "macos"), |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    if event.modifiers.control {
                        view.select_reflog(Some(index), cx);
                        view.open_commit_menu(index, event.position, cx);
                    }
                }),
            )
        })
        .child(reflog_selector_cell(&entry.selector))
        .child(reflog_description_cell(entry))
        .child(oid_cell(&entry.short))
        .child(date_cell(&entry.time))
}

/// `HEAD@{N}`: the name the entry goes by, and what sets two visits to one
/// commit apart.
fn reflog_selector_cell(selector: &str) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_SELECTOR))
        .pr_2()
        .truncate()
        .text_size(px(11.5))
        .text_color(theme::text())
        .child(selector.to_string())
}

/// What Git wrote of the move, its verb coloured apart. An entry no ref
/// reaches says so, since this list is the only thing naming its commit; one
/// whose object is gone is drawn faint with the reason instead — `lost` is
/// only read for an object still there, and would only repeat `gone`.
fn reflog_description_cell(entry: &ReflogEntry) -> Div {
    let (verb, rest) = reflog_description(&entry.description);
    div()
        .flex_1()
        .min_w(px(0.0))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .text_size(px(12.0))
        .map(|this| {
            if entry.present {
                this.text_color(theme::text())
            } else {
                this.text_color(theme::text_faint())
            }
        })
        .children((entry.lost && entry.present).then(|| warning_badge("no ref")))
        .children((!entry.present).then(|| warning_badge("gone")))
        .child(match rest.filter(|_| !verb.is_empty()) {
            Some(rest) => div()
                .flex()
                .flex_row()
                .items_baseline()
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_color(theme::accent())
                        .child(verb.to_string()),
                )
                .child(div().min_w(px(0.0)).truncate().child(format!(" {rest}")))
                .into_any_element(),
            None => div()
                .min_w(px(0.0))
                .truncate()
                .child(entry.description.to_string())
                .into_any_element(),
        })
}

/// A reflog description as Git wrote it — `commit: Fix`, `reset: moving to
/// main` — split at the first `: ` into the operation that moved HEAD and
/// what it says of it. A description without one is all rest: there is no
/// verb to colour.
fn reflog_description(text: &str) -> (&str, Option<&str>) {
    match text.split_once(": ") {
        Some((verb, rest)) => (verb, Some(rest)),
        None => ("", Some(text)),
    }
}

/// One line under the reflog rows, in the height of the history's "Load more"
/// strip: what Git said of a reading that failed, in the warning tint, or
/// that the log was cut at its limit. One line only, since a failure can run
/// long and the rows above are what the list is for.
fn reflog_strip(text: String, warning: bool) -> Div {
    let background = if warning {
        Hsla::from(rgb(0xf6eedb))
    } else {
        theme::topbar()
    };
    div()
        .flex_none()
        .w_full()
        .h(px(30.0))
        .px_2()
        .flex()
        .items_center()
        .justify_center()
        .border_t_1()
        .border_color(theme::border())
        .bg(background)
        .child(
            theme::hint(text)
                .map(|this| {
                    if warning {
                        this.text_color(theme::warning())
                    } else {
                        this
                    }
                })
                .min_w(px(0.0))
                .max_w_full()
                .truncate(),
        )
}

/// Which end of the comparison a row is, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    None,
    Base,
    Target,
}

/// Which end of the comparison history row `index` is, if any. `is_compare_end`
/// says whether it is one at all; the pair is only unfolded to tell the two
/// apart.
fn end_role(session: &Session, index: usize) -> End {
    if !session.is_compare_end(index) {
        return End::None;
    }
    match session.compare_ends() {
        Some((base, _)) if base == index => End::Base,
        _ => End::Target,
    }
}

#[allow(clippy::too_many_arguments)]
fn commit_row(
    position: usize,
    index: usize,
    row: HistoryRow,
    graph: &GraphRow,
    selected: bool,
    is_head: bool,
    merge: bool,
    collapsed: bool,
    gutter: Gutter,
    // `stash@{N}` when the row is a stash entry's commit.
    stash: Option<String>,
    end: End,
    comparing: bool,
    // What the bisect in progress makes of the row, if one runs.
    bisect: Bisect,
    own: bool,
    has_body: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let refs = state::ref_labels(&row.decorations);
    div()
        // The history index identifies the row, so it survives folding; clicks
        // speak positions, because that is what the state layer selects by.
        .id(index)
        .h(px(theme::ROW_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .px_2()
        .when(selected, |this| this.bg(theme::selection()))
        // An end keeps its tint while it is compared, hover or not, so both ends
        // stay findable while the other one is picked.
        .when(!selected && end != End::None, |this| {
            this.bg(theme::accent_soft())
        })
        // A suspect of a bisect in progress is tinted too, so the range still
        // to test stands out from the commits around it; it still hovers.
        .when(!selected && end == End::None && bisect.suspect, |this| {
            this.bg(theme::notice_soft())
                .hover(|style| style.bg(theme::hover()))
        })
        .when(!selected && end == End::None && !bisect.suspect, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, event: &ClickEvent, _window, cx| {
            // ⌘/Ctrl-click picks the ends of a comparison and shift-click grows
            // the range; the modifiers are read off the press, since a release
            // can already be unmodified.
            let (platform, shift) = match event {
                ClickEvent::Mouse(click) => {
                    (click.down.modifiers.platform, click.down.modifiers.shift)
                }
                _ => (false, false),
            };
            if platform {
                view.toggle_end_at(position, cx);
            } else if shift {
                view.extend_selection_to(position, cx);
            } else {
                view.select_index(position, cx);
            }
        }))
        // The menu acts on the row it was opened on, so that row is selected
        // first; a ⌃-click is the Mac's right button.
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                view.select_index(position, cx);
                view.open_commit_menu(position, event.position, cx);
            }),
        )
        .when(cfg!(target_os = "macos"), |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                    if event.modifiers.control {
                        view.select_index(position, cx);
                        view.open_commit_menu(position, event.position, cx);
                    }
                }),
            )
        })
        .child(gutter_cell(
            graph, gutter, index, position, merge, collapsed, cx,
        ))
        .child(body_cell(has_body))
        .child(subject_cell(&row.subject, is_head))
        .child(refs_cell(&refs, graph.track, is_head, stash.as_deref()))
        .child(oid_cell(row.oid.short()))
        .child(author_cell(&row.author, own))
        .child(date_cell(&row.date))
        // The end column is reserved on every row, or the columns would slide
        // sideways between the two ends and the rest.
        .when(comparing, |this| this.child(end_cell(end)))
        // So is the bisect column, between the marked rows and the rest.
        .when(bisect.running, |this| this.child(bisect_cell(bisect.mark)))
}

/// What a row is in the bisect in progress, if anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BisectMark {
    None,
    Good,
    Bad,
    Skip,
    /// The commit Git named the first bad one, once no other suspect is left.
    FirstBad,
}

/// How the bisect in progress bears on a row: whether its column is reserved
/// at all, whether the row is a suspect, and which mark it carries.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Bisect {
    running: bool,
    suspect: bool,
    mark: BisectMark,
}

/// Which mark of the bisect `oid` carries. The first bad commit outranks a
/// plain bad one, since it is the answer the bisect was for.
fn mark_of(bisect: Option<&BisectState>, oid: &CommitHash) -> BisectMark {
    let Some(state) = bisect else {
        return BisectMark::None;
    };
    if state
        .first_bad
        .as_ref()
        .is_some_and(|commit| &commit.oid == oid)
    {
        return BisectMark::FirstBad;
    }
    let marked = |commits: &[BisectCommit]| commits.iter().any(|commit| &commit.oid == oid);
    if marked(&state.bad) {
        BisectMark::Bad
    } else if marked(&state.good) {
        BisectMark::Good
    } else if marked(&state.skipped) {
        BisectMark::Skip
    } else {
        BisectMark::None
    }
}

/// The trailing column that names the marks of a bisect in progress: good in
/// the success tone, bad and the first bad one in the danger tone, skipped
/// faint.
fn bisect_cell(mark: BisectMark) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_BISECT))
        .pr_1()
        .flex()
        .flex_row()
        .items_center()
        .children(match mark {
            BisectMark::None => None,
            BisectMark::Good => Some(theme::badge("good", theme::success(), rgb(0xe4f0e8).into())),
            BisectMark::Bad => Some(theme::badge("bad", theme::danger(), theme::danger_soft())),
            BisectMark::Skip => Some(theme::badge("skip", theme::text_muted(), theme::chip())),
            BisectMark::FirstBad => Some(theme::badge(
                "first bad",
                theme::danger(),
                theme::danger_soft(),
            )),
        })
}

/// The commit graph of one row, drawn as orthogonal segments: every line
/// entering from above ends at the dot's row, every line leaving starts there,
/// and a line that merely passes shifts columns just below the dot so it never
/// reads as a parent. Lanes beyond the last column share it, so every row keeps
/// its dot.
///
/// A merge draws a bigger dot and owns a clickable cell that folds and unfolds
/// it; folded, the dot becomes a ring in the lane's color around a hole.
fn gutter_cell(
    graph: &GraphRow,
    gutter: Gutter,
    index: usize,
    position: usize,
    merge: bool,
    collapsed: bool,
    cx: &Context<Workspace>,
) -> AnyElement {
    let middle = theme::ROW_HEIGHT / 2.0;
    let shift = middle + 5.0;
    let lines = graph.edges.iter().map(|edge| {
        let color = theme::track_color(edge.track);
        let (from, to) = (gutter.x(edge.from), gutter.x(edge.to));
        match edge.kind {
            EdgeKind::Into => vec![
                vertical(from, 0.0, middle, color),
                horizontal(middle, from, to, color),
            ],
            EdgeKind::OutOf => vec![
                horizontal(middle, from, to, color),
                vertical(to, middle, theme::ROW_HEIGHT, color),
            ],
            EdgeKind::Through if from == to => vec![vertical(from, 0.0, theme::ROW_HEIGHT, color)],
            EdgeKind::Through => vec![
                vertical(from, 0.0, shift, color),
                horizontal(shift, from, to, color),
                vertical(to, shift, theme::ROW_HEIGHT, color),
            ],
        }
    });
    let size = if merge { MERGE_DOT_SIZE } else { DOT_SIZE };
    let lane_x = gutter.x(graph.lane);
    let cell = div()
        .flex_none()
        .w(px(gutter.width))
        .h_full()
        .relative()
        .children(lines.flatten())
        .child(dot(middle, lane_x, size, theme::track_color(graph.track)))
        .when(collapsed, |this| {
            this.child(dot(
                middle,
                lane_x,
                size - 2.0 * RING_WIDTH,
                theme::surface(),
            ))
        });
    if !merge {
        return cell.into_any_element();
    }
    div()
        .id(format!("gutter/{index}"))
        .flex_none()
        .h_full()
        .cursor_pointer()
        .on_click(cx.listener(move |view, _, _window, cx| view.toggle_fold_at(position, cx)))
        .child(cell)
        .into_any_element()
}

/// A circle of `size` centered on (`x`, `middle`) of the gutter cell.
fn dot(middle: f32, x: f32, size: f32, color: Hsla) -> Div {
    div()
        .absolute()
        .top(px(middle - size / 2.0))
        .left(px(x - size / 2.0))
        .size(px(size))
        .rounded(px(size / 2.0))
        .bg(color)
}

fn vertical(x: f32, top: f32, bottom: f32, color: Hsla) -> Div {
    bar(x - LINE_WIDTH / 2.0, top, LINE_WIDTH, bottom - top, color)
}

fn horizontal(y: f32, from: f32, to: f32, color: Hsla) -> Div {
    let (left, right) = if from <= to { (from, to) } else { (to, from) };
    bar(
        left - LINE_WIDTH / 2.0,
        y - LINE_WIDTH / 2.0,
        right - left + LINE_WIDTH,
        LINE_WIDTH,
        color,
    )
}

fn bar(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Div {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(width))
        .h(px(height))
        .bg(color)
}

/// `≡` on a commit whose message says more than its subject; the empty spacer
/// on the others keeps every subject in the same column.
fn body_cell(has_body: bool) -> Div {
    div()
        .flex_none()
        .w(px(10.0))
        .text_size(px(10.0))
        .text_color(theme::text_faint())
        .children(has_body.then_some("≡"))
}

/// The subject on one line, its leading verb coloured apart. Only the rest may
/// shrink, so a long subject ellipsizes after the verb instead of hiding it.
fn subject_cell(subject: &str, is_head: bool) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .pr_2()
        .flex()
        .flex_row()
        .items_baseline()
        .text_size(px(12.0))
        .text_color(theme::text())
        .when(is_head, |this| this.font_weight(FontWeight::SEMIBOLD))
        .child(match state::split_subject(subject) {
            Some((verb, rest)) => div()
                .flex()
                .flex_row()
                .items_baseline()
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_color(theme::accent())
                        .child(verb.to_string()),
                )
                .child(div().min_w(px(0.0)).truncate().child(format!(" {rest}")))
                .into_any_element(),
            None => div()
                .min_w(px(0.0))
                .truncate()
                .child(subject.to_string())
                .into_any_element(),
        })
}

/// Ref badges take the color of the lane the commit sits on, so a label can be
/// matched to its line; the current branch keeps the accent. A stash entry's
/// `stash@{N}` comes before every ref badge, since it is what tells the entry
/// apart from the commits around it.
fn refs_cell(refs: &[String], track: TrackId, is_head: bool, stash: Option<&str>) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_REFS))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .overflow_hidden()
        .children(stash.map(warning_badge))
        .children(
            refs.iter()
                .take(MAX_REF_BADGES)
                .enumerate()
                .map(|(position, label)| {
                    // Decorations put `HEAD -> branch` first.
                    if position == 0 && is_head {
                        theme::badge(label.clone(), theme::accent(), theme::accent_soft())
                            .font_weight(FontWeight::SEMIBOLD)
                    } else {
                        theme::badge(label.clone(), theme::track_color(track), theme::chip())
                    }
                }),
        )
        .children(
            (refs.len() > MAX_REF_BADGES)
                .then(|| theme::hint(format!("+{}", refs.len() - MAX_REF_BADGES)).flex_none()),
        )
}

/// The chip of a stash entry's row, of a reflog entry no ref reaches and of
/// one whose object is gone, in the look of the detached HEAD badge in the
/// toolbar: a warning tint, because each names a commit nothing else will
/// keep — no branch names it, and `git stash` will not keep it forever.
fn warning_badge(text: &str) -> Div {
    theme::badge(text.to_string(), theme::warning(), rgb(0xf6eedb).into())
}

fn oid_cell(short: &str) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_OID))
        .pr_2()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(short.to_string())
}

/// The author over an avatar placeholder; the user's own commits are the ones
/// worth spotting while scanning, so they take the accent.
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

/// A 16px circle with the initials of `name`; the 24px row has no room for the
/// 18px one the details pane draws.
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

/// The trailing column that names the two ends of a comparison. Every row of
/// the frame carries it while one is active, so the other columns stay put.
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

/// The button gives way to a status line while a page is in flight, so the same
/// request cannot be queued twice.
fn render_load_more(paging: bool, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .w_full()
        .h(px(30.0))
        .flex()
        .items_center()
        .justify_center()
        .border_t_1()
        .border_color(theme::border())
        .bg(theme::topbar())
        .child(if paging {
            theme::hint("Loading…").into_any_element()
        } else {
            theme::button(
                "load-more",
                "Load more",
                false,
                cx.listener(|view, _, _window, cx| view.load_more(cx)),
            )
            .into_any_element()
        })
        .child(div().flex_none().w_1())
}

#[cfg(test)]
mod tests {
    use pitui_core::CommitHash;
    use pitui_git::desktop::bisect_ops::{BisectCommit, BisectState};

    use super::{BisectMark, mark_of, reflog_description, selected_text};

    fn marked(char: char) -> BisectCommit {
        BisectCommit {
            oid: CommitHash(char.to_string().repeat(40)),
            short: char.to_string().repeat(8),
            subject: String::new(),
        }
    }

    fn bisect(good: &str, bad: &str, skipped: &str, first_bad: Option<char>) -> BisectState {
        BisectState {
            running: true,
            started_from: Some("main".to_string()),
            good: good.chars().map(marked).collect(),
            bad: bad.chars().map(marked).collect(),
            skipped: skipped.chars().map(marked).collect(),
            step: None,
            candidates: Vec::new(),
            candidates_total: 0,
            candidates_known: true,
            first_bad: first_bad.map(marked),
            ambiguous: false,
        }
    }

    fn oid(char: char) -> CommitHash {
        CommitHash(char.to_string().repeat(40))
    }

    #[test]
    fn a_bisect_marks_its_ends_and_names_the_first_bad_one() {
        let state = bisect("a", "b", "c", Some('d'));
        assert_eq!(mark_of(Some(&state), &oid('a')), BisectMark::Good);
        assert_eq!(mark_of(Some(&state), &oid('b')), BisectMark::Bad);
        assert_eq!(mark_of(Some(&state), &oid('c')), BisectMark::Skip);
        assert_eq!(mark_of(Some(&state), &oid('d')), BisectMark::FirstBad);
        assert_eq!(mark_of(Some(&state), &oid('e')), BisectMark::None);
        assert_eq!(mark_of(None, &oid('a')), BisectMark::None);
    }

    #[test]
    fn the_first_bad_mark_outranks_a_plain_bad_one() {
        let mut state = bisect("", "d", "", Some('d'));
        assert_eq!(mark_of(Some(&state), &oid('d')), BisectMark::FirstBad);
        state.first_bad = None;
        assert_eq!(mark_of(Some(&state), &oid('d')), BisectMark::Bad);
    }

    #[test]
    fn a_description_splits_into_its_verb_and_the_rest() {
        assert_eq!(reflog_description("commit: Fix"), ("commit", Some("Fix")));
        assert_eq!(
            reflog_description("checkout: moving from main to side"),
            ("checkout", Some("moving from main to side"))
        );
        assert_eq!(
            reflog_description("commit (merge): Merge branch 'side'"),
            ("commit (merge)", Some("Merge branch 'side'"))
        );
    }

    #[test]
    fn a_description_without_a_verb_colon_is_all_rest() {
        assert_eq!(reflog_description("rebase"), ("", Some("rebase")));
        assert_eq!(reflog_description(""), ("", Some("")));
        // Only `: ` ends the verb: a bare colon is part of the text.
        assert_eq!(reflog_description("commit:"), ("", Some("commit:")));
    }

    #[test]
    fn only_a_range_of_rows_is_named() {
        assert_eq!(selected_text(2).as_deref(), Some("2 commits selected"));
        assert_eq!(selected_text(7).as_deref(), Some("7 commits selected"));
        assert_eq!(selected_text(1), None);
        assert_eq!(selected_text(0), None);
    }
}
