//! History pane: column heads, the virtualized commit list with its lane
//! gutter, and the details of the selected commit.

use std::ops::Range;
use std::time::SystemTime;

use gpui::{
    AnyElement, Context, Div, FontWeight, Hsla, Stateful, div, prelude::*, px, uniform_list,
};
use pitui_core::{EdgeKind, GraphRow};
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
        .child(render_list(view, session, gutter, cx))
        .when(session.has_more(), |this| this.child(render_load_more(cx)))
        .child(render_details(view, cx))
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
    let count = session.history().len();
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
                for index in range {
                    let Some(row) = session.history().get(index) else {
                        continue;
                    };
                    let Some(graph) = session.graph().get(index) else {
                        continue;
                    };
                    rows.push(commit_row(
                        index,
                        row.clone(),
                        graph,
                        selected == Some(index),
                        head.as_ref() == Some(&row.oid),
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
    index: usize,
    row: HistoryRow,
    graph: &GraphRow,
    selected: bool,
    is_head: bool,
    gutter: Gutter,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let refs = state::ref_labels(&row.decorations);
    div()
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
        .on_click(cx.listener(move |view, _, _window, cx| view.select_index(index, cx)))
        .child(gutter_cell(graph, gutter))
        .child(subject_cell(&row.subject, is_head))
        .child(refs_cell(&refs))
        .child(oid_cell(&row.oid))
        .child(author_cell(&row.author))
        .child(date_cell(&row.date))
}

/// The commit graph of one row, drawn as orthogonal segments: every line
/// entering from above ends at the dot's row, every line leaving starts there,
/// and a line that merely passes shifts columns just below the dot so it never
/// reads as a parent. Lanes beyond the last column share it, so every row keeps
/// its dot.
fn gutter_cell(graph: &GraphRow, gutter: Gutter) -> Div {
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
    let dot_x = gutter.x(graph.lane) - DOT_SIZE / 2.0;
    div()
        .flex_none()
        .w(px(gutter.width))
        .h_full()
        .relative()
        .children(lines.flatten())
        .child(
            div()
                .absolute()
                .top(px(middle - DOT_SIZE / 2.0))
                .left(px(dot_x))
                .size(px(DOT_SIZE))
                .rounded(px(DOT_SIZE / 2.0))
                .bg(theme::track_color(graph.track)),
        )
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

fn refs_cell(refs: &[String]) -> Div {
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
                .map(|label| theme::badge(label.clone(), theme::accent(), theme::accent_soft())),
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

fn render_load_more(cx: &Context<Workspace>) -> Div {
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
        .child(theme::button(
            "load-more",
            "Load more",
            false,
            cx.listener(|view, _, _window, cx| view.load_more(cx)),
        ))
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
