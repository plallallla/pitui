//! History pane: column heads, the virtualized commit list with its lane
//! gutter, and the details of the selected commit.

use std::ops::Range;
use std::time::SystemTime;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, FontWeight, Hsla, SharedString, Stateful, Window,
    div, prelude::*, px, uniform_list,
};
use pitui_core::{EdgeKind, GraphRow, TrackId};
use pitui_git::desktop::{Details, HistoryRow};

use crate::state::{self, Session};
use crate::theme;
use crate::workspace::Workspace;

const COLUMN_REFS: f32 = 132.0;
const COLUMN_OID: f32 = 76.0;
const COLUMN_AUTHOR: f32 = 140.0;
const COLUMN_DATE: f32 = 104.0;
const MAX_REF_BADGES: usize = 2;
/// File rows listed in the details pane; the rest are only counted.
const MAX_FILE_ROWS: usize = 200;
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

pub(crate) fn render_history(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    if session.history().is_empty() {
        return div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .child(render_columns(Gutter::new(0).width))
            .child(empty_history(session));
    }
    let gutter = Gutter::new(session.lane_count());
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(render_columns(gutter.width))
        .children(render_conditions(session, cx))
        .child(render_list(view, session, gutter, cx))
        .when(session.has_more(), |this| {
            this.child(render_load_more(session.is_paging(), cx))
        })
        .child(render_details(view, cx))
}

/// The thin strip above the list that names every active condition — a limited
/// scope, first-parent mode, folded merges — with the control that clears it.
fn render_conditions(session: &Session, cx: &Context<Workspace>) -> Option<Div> {
    let mut chips: Vec<AnyElement> = Vec::new();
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
                    cx.listener(|view, _, _window, cx| view.unfold_all(cx)),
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
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .child(
            div()
                .text_size(px(13.0))
                .text_color(theme::text())
                .child(title),
        )
        .child(theme::hint(message))
}

fn render_columns(gutter: f32) -> Div {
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
        .child(div().flex_none().w(px(gutter)))
        .child(theme::caption("MESSAGE").flex_1().min_w(px(0.0)))
        .child(theme::caption("REFS").flex_none().w(px(COLUMN_REFS)))
        .child(theme::caption("COMMIT").flex_none().w(px(COLUMN_OID)))
        .child(theme::caption("AUTHOR").flex_none().w(px(COLUMN_AUTHOR)))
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
                    rows.push(commit_row(
                        position,
                        index,
                        row.clone(),
                        graph,
                        selected == Some(index),
                        head.as_ref() == Some(&row.oid),
                        session.is_merge(index),
                        session.is_collapsed(index),
                        gutter,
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
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, _, _window, cx| view.select_index(position, cx)))
        .child(gutter_cell(
            graph, gutter, index, position, merge, collapsed, cx,
        ))
        .child(subject_cell(&row.subject, is_head))
        .child(refs_cell(&refs, graph.track, is_head))
        .child(oid_cell(&row.oid))
        .child(author_cell(&row.author))
        .child(date_cell(&row.date))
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

fn subject_cell(subject: &str, is_head: bool) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .pr_2()
        .truncate()
        .text_size(px(12.0))
        .text_color(theme::text())
        .when(is_head, |this| this.font_weight(FontWeight::SEMIBOLD))
        .child(subject.to_string())
}

/// Ref badges take the color of the lane the commit sits on, so a label can be
/// matched to its line; the current branch keeps the accent.
fn refs_cell(refs: &[String], track: TrackId, is_head: bool) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_REFS))
        .pr_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .overflow_hidden()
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

fn oid_cell(oid: &pitui_core::CommitHash) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_OID))
        .pr_2()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(oid.short().to_string())
}

fn author_cell(author: &str) -> Div {
    div()
        .flex_none()
        .w(px(COLUMN_AUTHOR))
        .pr_2()
        .truncate()
        .text_size(px(11.0))
        .text_color(theme::text_muted())
        .child(author.to_string())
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

pub(crate) fn render_details(view: &Workspace, cx: &Context<Workspace>) -> Div {
    let Some(session) = view.session(cx) else {
        return details_shell(div().flex_1().px_3().py_2().child(theme::hint(
            "Select a commit to read its message and changed files.",
        )));
    };
    let Some(row) = session.selected_row().cloned() else {
        return details_shell(div().flex_1().px_3().py_2().child(theme::hint(
            "Select a commit to read its message and changed files.",
        )));
    };
    let body = match (session.details(), session.details_failure()) {
        (Some(details), _) => details_body(&row, details),
        (None, Some(failure)) => details_scroll(vec![
            div()
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(theme::danger())
                .child(failure.to_string())
                .into_any_element(),
            div()
                .flex_none()
                .pt_1()
                .child(theme::button(
                    "retry-details",
                    "Try Again",
                    false,
                    cx.listener(|view, _, _window, cx| view.retry_details(cx)),
                ))
                .into_any_element(),
        ]),
        (None, None) => details_scroll(vec![theme::hint("Loading commit…").into_any_element()]),
    };
    let copied = session.copied();
    let oid = row.oid.clone();
    details_shell(
        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(details_header(&oid, copied, cx))
            .child(body),
    )
}

fn details_scroll(children: Vec<AnyElement>) -> Stateful<Div> {
    div()
        .id("commit-details")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .px_3()
        .py_2()
        .flex()
        .flex_col()
        .gap_1()
        .children(children)
}

fn details_shell(child: impl gpui::IntoElement) -> Div {
    div()
        .flex_none()
        .h(px(theme::DETAILS_HEIGHT))
        .w_full()
        .flex()
        .flex_col()
        .bg(theme::topbar())
        .border_t_1()
        .border_color(theme::border())
        .child(child)
}

fn details_header(oid: &pitui_core::CommitHash, copied: bool, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .h(px(28.0))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .child(theme::caption("COMMIT"))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme::text_muted())
                .child(oid.short().to_string()),
        )
        .child(div().flex_1())
        .when(copied, |this| {
            this.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::success())
                    .child("Copied to clipboard"),
            )
        })
        .child(theme::button(
            "copy-oid",
            "Copy OID",
            false,
            cx.listener(|view, _, _window, cx| view.copy_oid(cx)),
        ))
}

fn details_body(row: &HistoryRow, details: &Details) -> Stateful<Div> {
    let mut lines = details.message.lines();
    let subject = lines.next().unwrap_or_default().to_string();
    let rest: Vec<&str> = lines.collect();
    let parents = row
        .parents
        .iter()
        .map(|parent| parent.short().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut children = vec![
        div()
            .w_full()
            .text_size(px(12.0))
            .line_height(px(17.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(subject)
            .into_any_element(),
    ];
    children.extend(rest.iter().map(|line| {
        div()
            .w_full()
            .text_size(px(11.5))
            .line_height(px(16.0))
            .text_color(theme::text_muted())
            .child(line.to_string())
            .into_any_element()
    }));
    children.extend([
        div().flex_none().py_1().into_any_element(),
        meta_row("AUTHOR", row.author.clone()).into_any_element(),
        meta_row("DATE", row.date.clone()).into_any_element(),
        meta_row(
            "PARENTS",
            if parents.is_empty() {
                "none (root commit)".to_string()
            } else {
                parents
            },
        )
        .into_any_element(),
        meta_row("COMMIT", row.oid.0.clone()).into_any_element(),
        files_section(&details.paths).into_any_element(),
    ]);
    details_scroll(children)
}

fn meta_row(label: &'static str, value: String) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_start()
        .gap_2()
        .child(div().flex_none().w(px(56.0)).child(theme::caption(label)))
        .child(
            div()
                .min_w(px(0.0))
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::text())
                .child(value),
        )
}

fn files_section(paths: &[pitui_core::GitPath]) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .pt_1()
        .child(theme::caption(format!("FILES ({})", paths.len())))
        .when(paths.is_empty(), |this| {
            this.child(theme::hint("No file changes recorded."))
        })
        .children(paths.iter().take(MAX_FILE_ROWS).map(|path| {
            div()
                .w_full()
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::text_muted())
                .child(path.as_str().to_string())
        }))
        .when(paths.len() > MAX_FILE_ROWS, |this| {
            this.child(theme::hint(format!(
                "Showing the first {MAX_FILE_ROWS} of {} files; {} more not listed.",
                paths.len(),
                paths.len() - MAX_FILE_ROWS
            )))
        })
}
