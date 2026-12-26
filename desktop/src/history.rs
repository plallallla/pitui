//! History pane: column heads, the virtualized commit list with its lane
//! gutter, and the details of the selected commit.

use std::ops::Range;
use std::time::SystemTime;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, FontWeight, Hsla, SharedString, Stateful,
    Window, canvas, div, prelude::*, px, rgb, size, uniform_list,
};
use pitui_core::{EdgeKind, GraphRow, TrackId};
use pitui_git::desktop::HistoryRow;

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
        .child(render_columns(
            gutter.width,
            session.compare_ends().is_some(),
        ))
        .children(render_conditions(session, cx))
        .child(if session.history().is_empty() {
            empty_history(session).into_any_element()
        } else {
            split_pane(view, session, gutter, window, cx)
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
        .child(render_list(view, session, gutter, cx))
        .children(
            session
                .has_more()
                .then(|| render_load_more(session.is_paging(), cx)),
        )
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

fn render_columns(gutter: f32, comparing: bool) -> Div {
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
        .when(comparing, |this| {
            this.child(theme::caption("").flex_none().w(px(COLUMN_END)))
        })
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
                let ends = session.compare_ends();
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
                        selected == Some(index),
                        head.as_ref() == Some(&row.oid),
                        session.is_merge(index),
                        session.is_collapsed(index),
                        gutter,
                        stash,
                        end_role(session, index),
                        ends.is_some(),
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
        .when(!selected && end == End::None, |this| {
            this.hover(|style| style.bg(theme::hover()))
        })
        .on_click(cx.listener(move |view, event: &ClickEvent, _window, cx| {
            // ⌘/Ctrl-click picks the ends of a comparison; the modifier is read
            // off the press, since a release can already be unmodified.
            let platform = match event {
                ClickEvent::Mouse(click) => click.down.modifiers.platform,
                _ => false,
            };
            if platform {
                view.toggle_end_at(position, cx);
            } else {
                view.select_index(position, cx);
            }
        }))
        .child(gutter_cell(
            graph, gutter, index, position, merge, collapsed, cx,
        ))
        .child(body_cell(has_body))
        .child(subject_cell(&row.subject, is_head))
        .child(refs_cell(&refs, graph.track, is_head, stash.as_deref()))
        .child(oid_cell(&row.oid))
        .child(author_cell(&row.author, own))
        .child(date_cell(&row.date))
        // The end column is reserved on every row, or the columns would slide
        // sideways between the two ends and the rest.
        .when(comparing, |this| this.child(end_cell(end)))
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
        .children(stash.map(stash_badge))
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

/// The chip of a stash entry's row, in the look of the detached HEAD badge in
/// the toolbar: a warning tint, because an entry is a commit no branch names
/// and `git stash` will not keep it forever.
fn stash_badge(selector: &str) -> Div {
    theme::badge(selector.to_string(), theme::warning(), rgb(0xf6eedb).into())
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
