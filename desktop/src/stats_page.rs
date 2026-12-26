//! The Statistics page: who committed, when, and where the work went.
//!
//! [`StatsState`] owns the scope, the span, the request in flight and the
//! answer; this module draws them. The charts read the answer as it landed
//! while the next one runs behind the header — the page never waits. The heat
//! map lays one level of directories out with [`treemap::squarify`] over the
//! width the body measured on the last frame, so a resize settles into shape
//! on the frame after it.

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, FontWeight, Hsla, SharedString, Stateful,
    Window, div, prelude::*, px, rgb,
};
use pitui_git::desktop::stats_ops::{AuthorCount, DirectoryHeat, MonthCount, Stats};

use crate::details;
use crate::state::Session;
use crate::stats_state::{AUTHOR_ROWS, Heat, STATS_LIMIT, StatsOver, StatsSpan, StatsState};
use crate::theme;
use crate::treemap::{self, Tile};
use crate::workspace::Workspace;

/// Width of an author's bar at the full share of the busiest author.
const AUTHOR_BAR_WIDTH: f32 = 160.0;
/// Height the bars of a chart grow to at the busiest bucket.
const BAR_MAX_HEIGHT: f32 = 72.0;
/// The months one chart lists; older ones stay in the summary's range.
const MONTH_BARS: usize = 24;
/// Height of the heat map, whatever the width of the window.
const TREEMAP_HEIGHT: f32 = 260.0;
/// Gap between two tiles of the heat map, taken off the tiles themselves so
/// the map still fills its rectangle whole.
const TILE_GAP: f32 = 1.0;
/// A tile at least this wide and this high carries its label and its count.
const TILE_FULL_WIDTH: f32 = 40.0;
const TILE_FULL_HEIGHT: f32 = 18.0;
/// Below this a tile is too small for even its label and shows only its color.
const TILE_LABEL_WIDTH: f32 = 18.0;
const TILE_LABEL_HEIGHT: f32 = 12.0;
/// Widths of one bar in each chart: weekdays have room, hours do not.
const WEEKDAY_BAR_WIDTH: f32 = 28.0;
const HOUR_BAR_WIDTH: f32 = 8.0;
const MONTH_BAR_WIDTH: f32 = 14.0;

/// Abbreviations of the months, for the labels of the month chart.
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The days the weekday chart labels, Monday first, as the statistic counts.
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

pub(crate) fn render_stats_page(
    view: &Workspace,
    session: &Session,
    _window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let stats = session.stats();
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .child(header(stats, cx))
        .children(stats.failure().map(failure_strip))
        .child(body(view, session, cx))
}

// --- the header ------------------------------------------------------------

/// The title over the scope and the span, with the refresh and the close of
/// every page. The scope and the span read as segments: the one on screen is
/// highlighted and the rest take the pointer.
fn header(stats: &StatsState, cx: &Context<Workspace>) -> Div {
    let running = stats.running().is_some();
    let over = stats.over();
    let span = stats.span();
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1p5()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child("Statistics"),
                )
                .child(div().flex_1().min_w(px(0.0)))
                .children(running.then(|| reading_button().into_any_element()))
                .when(!running, |this| {
                    this.child(
                        theme::button(
                            "stats-refresh",
                            "Refresh",
                            false,
                            cx.listener(|view, _, _, cx| view.refresh_stats(cx)),
                        )
                        .into_any_element(),
                    )
                })
                .child(theme::tab_button(
                    "stats-close",
                    "\u{00d7}",
                    cx.listener(|view, _, window, cx| view.close_page(window, cx)),
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(theme::caption("SCOPE"))
                .children(
                    [StatsOver::Branch, StatsOver::All]
                        .into_iter()
                        .enumerate()
                        .map(|(index, choice)| {
                            chip(
                                ("stats-over", index),
                                choice.label(),
                                over == choice,
                                cx.listener(move |view, _, _, cx| view.set_stats_over(choice, cx)),
                            )
                        }),
                )
                .child(theme::caption("SPAN"))
                .children(
                    StatsSpan::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, choice)| {
                            chip(
                                ("stats-span", index),
                                choice.label(),
                                span == choice,
                                cx.listener(move |view, _, _, cx| view.set_stats_span(choice, cx)),
                            )
                        }),
                ),
        )
}

/// The refresh button while Git reads: the same shape without the pointer, so
/// a slow statistic does not read as a click away.
fn reading_button() -> Div {
    div()
        .h(px(26.0))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(5.0))
        .bg(theme::accent_soft())
        .text_size(px(11.5))
        .line_height(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_faint())
        .child("Reading\u{2026}")
}

/// One segment of the header's controls, the active one highlighted.
fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(22.0))
        .px_2()
        .flex()
        .items_center()
        .rounded(px(4.0))
        .text_size(px(11.0))
        .line_height(px(13.0))
        .cursor_pointer()
        .map(|this| {
            if active {
                this.bg(theme::chip())
                    .text_color(theme::accent())
                    .font_weight(FontWeight::MEDIUM)
            } else {
                this.text_color(theme::text_muted())
                    .hover(|style| style.bg(theme::hover()))
            }
        })
        .on_click(on_click)
        .child(label.into())
}

// --- the body --------------------------------------------------------------

/// The body under the header: the sections while a statistic is on screen,
/// else the one line that says what the page waits for.
fn body(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    let stats = session.stats();
    div()
        .key_context("StatsPage")
        .track_focus(&view.results_focus())
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .child(match stats.stats() {
            Some(answer) => sections(view, session, answer, cx).into_any_element(),
            None => message_state(match stats.running() {
                Some(_) => reading_message(stats.over(), stats.span()),
                None => "No statistics yet.".to_owned(),
            })
            .into_any_element(),
        })
}

/// The sections over the column that scrolls them.
fn sections(
    view: &Workspace,
    session: &Session,
    answer: &Stats,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let mut children: Vec<AnyElement> = Vec::new();
    children.push(summary(answer).into_any_element());
    if answer.commits == 0 {
        children.push(theme::hint("No commits in this range.").into_any_element());
    } else {
        children.push(author_section(answer, session).into_any_element());
        children.push(weekday_section(answer).into_any_element());
        children.push(hour_section(answer).into_any_element());
        children.push(month_section(answer).into_any_element());
    }
    children.push(directories_section(view, session, answer, cx).into_any_element());
    div()
        .id("stats-body")
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_2()
        .px_3()
        .py_2()
        .children(children)
}

/// One section: a heading in the hint color over a divider, then its content.
fn section(title: &'static str, content: Vec<AnyElement>) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex_none()
                .w_full()
                .pt(px(2.0))
                .border_t_1()
                .border_color(theme::border())
                .child(theme::hint(title)),
        )
        .children(content)
}

/// The empty body's one line, centred where the sections would be.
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

// --- the summary -----------------------------------------------------------

/// The numbers of the whole range, and what they were read from.
fn summary(answer: &Stats) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(17.0))
                .text_color(theme::text())
                .child(summary_line(answer)),
        )
        .children(range_line(answer.first.as_deref(), answer.last.as_deref()).map(theme::hint))
        .children(answer.truncated.then(|| {
            theme::hint(format!(
                "more than {STATS_LIMIT} commits matched; the statistic reads the newest"
            ))
        }))
}

// --- the author table ------------------------------------------------------

/// The authors, the busiest first, each with its bar and its percent.
fn author_section(answer: &Stats, session: &Session) -> Div {
    let largest = answer
        .by_author
        .iter()
        .map(|author| author.commits)
        .max()
        .unwrap_or(0);
    let total: u32 = answer.by_author.iter().map(|author| author.commits).sum();
    let user = session.user_email();
    let mut content: Vec<AnyElement> = answer
        .by_author
        .iter()
        .take(AUTHOR_ROWS)
        .map(|author| {
            let own = user.is_some_and(|email| author.email.eq_ignore_ascii_case(email));
            author_row(author, largest, total, own).into_any_element()
        })
        .collect();
    let more = answer.by_author.len().saturating_sub(AUTHOR_ROWS);
    if more > 0 {
        content.push(theme::hint(format!("+{more} more authors")).into_any_element());
    }
    section("By author", content)
}

/// One author: the name over its commits, a bar that reaches as far as the
/// busiest author's and the percent of the whole it holds.
fn author_row(author: &AuthorCount, largest: u32, total: u32, own: bool) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::text())
                .map(|this| {
                    if own {
                        this.font_weight(FontWeight::SEMIBOLD)
                    } else {
                        this
                    }
                })
                .child(author.name.clone()),
        )
        .child(
            div()
                .flex_none()
                .w(px(44.0))
                .text_size(px(11.0))
                .text_color(theme::text_muted())
                .child(author.commits.to_string()),
        )
        .child(
            div()
                .flex_none()
                .w(px(AUTHOR_BAR_WIDTH))
                .h(px(8.0))
                .rounded(px(4.0))
                .bg(theme::accent_soft())
                .child(
                    div()
                        .h_full()
                        .rounded(px(4.0))
                        .bg(theme::accent())
                        .w(px(share_of(author.commits, largest) * AUTHOR_BAR_WIDTH)),
                ),
        )
        .child(
            div()
                .flex_none()
                .w(px(40.0))
                .text_size(px(11.0))
                .text_color(theme::text_muted())
                .child(author_percent(author.commits, total)),
        )
}

// --- the charts ------------------------------------------------------------

/// Commits per weekday, Monday first as the statistic counts them.
fn weekday_section(answer: &Stats) -> Div {
    let largest = answer.by_weekday.iter().copied().max().unwrap_or(0);
    let content = vec![
        chart_row(WEEKDAYS.iter().enumerate().map(|(index, label)| {
            chart_column(
                label,
                answer.by_weekday[index],
                largest,
                WEEKDAY_BAR_WIDTH,
                true,
            )
        }))
        .into_any_element(),
    ];
    section("By weekday", content)
}

/// Commits per hour of the author's day, labelled every six hours.
fn hour_section(answer: &Stats) -> Div {
    let largest = answer.by_hour.iter().copied().max().unwrap_or(0);
    let content = vec![
        chart_row((0..24usize).map(|hour| {
            chart_column(
                &hour_label(hour).unwrap_or_default(),
                answer.by_hour[hour],
                largest,
                HOUR_BAR_WIDTH,
                false,
            )
        }))
        .into_any_element(),
    ];
    section("By hour", content)
}

/// Commits per month over the last two years of the range.
fn month_section(answer: &Stats) -> Div {
    let months = months_shown(&answer.by_month);
    let largest = months.iter().map(|month| month.commits).max().unwrap_or(0);
    let content = vec![
        chart_row(months.iter().map(|month| {
            chart_column(
                &month_label(month.year, month.month),
                month.commits,
                largest,
                MONTH_BAR_WIDTH,
                true,
            )
        }))
        .into_any_element(),
    ];
    section("By month", content)
}

/// One row of a chart: its columns share the width of the section.
fn chart_row(columns: impl Iterator<Item = Div>) -> Div {
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .gap_0p5()
        .children(columns)
}

/// One column of a chart: the count over a bar that grows to the share of the
/// busiest bucket, over the label. An empty bucket still shows a stub, so the
/// day it stands for is not mistaken for a missing one.
fn chart_column(label: &str, count: u32, largest: u32, bar_w: f32, with_count: bool) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .items_center()
        .gap_1()
        .children(with_count.then(|| theme::caption(count.to_string())))
        .child(
            div()
                .h(px(BAR_MAX_HEIGHT))
                .w_full()
                .flex()
                .items_end()
                .justify_center()
                .child(
                    div()
                        .w(px(bar_w))
                        .h(px(bar_height(count, largest)))
                        .rounded(px(2.0))
                        .bg(theme::accent()),
                ),
        )
        .child(theme::caption(label.to_string()))
}

// --- the heat map ----------------------------------------------------------

/// The directories of the statistic on screen: the path it sits in, the
/// directory itself, and the treemap of the level below it.
fn directories_section(
    view: &Workspace,
    session: &Session,
    answer: &Stats,
    cx: &Context<Workspace>,
) -> Div {
    let Some(heat) = session.stats().heat() else {
        return section(
            "Directories",
            vec![theme::hint("No directories to map.").into_any_element()],
        );
    };
    let mut content: Vec<AnyElement> = vec![breadcrumbs(&heat, cx).into_any_element()];
    content.extend(heat.here.as_ref().map(|here| {
        theme::hint(format!(
            "own commits: {} \u{b7} files: {}",
            here.own_commits, here.files
        ))
        .into_any_element()
    }));
    content.extend(
        answer
            .directories_truncated
            .then(|| theme::hint("more directories matched than are shown").into_any_element()),
    );
    content.push(heat_map(view, &heat, cx).into_any_element());
    section("Directories", content)
}

/// The path the heat map sits in, as chips: `All` for the root, then one chip
/// per component, each zooming into the path it names, and the way up.
fn breadcrumbs(heat: &Heat, cx: &Context<Workspace>) -> Div {
    let crumbs = breadcrumb_paths(&heat.directory);
    let total = crumbs.len();
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .child(chip(
            "stats-heat-root",
            "All",
            heat.directory.is_empty(),
            cx.listener(|view, _, _, cx| view.zoom_heat_into(String::new(), cx)),
        ))
        .children(crumbs.into_iter().enumerate().map(|(index, (path, name))| {
            chip(
                ("stats-heat", index),
                name,
                index + 1 == total,
                cx.listener(move |view, _, _, cx| view.zoom_heat_into(path.clone(), cx)),
            )
        }))
        .when(!heat.directory.is_empty(), |this| {
            this.child(details::small_button(
                "stats-heat-up",
                "\u{2039} Up",
                cx.listener(|view, _, _, cx| view.zoom_heat_out(cx)),
            ))
        })
}

/// The treemap of the level below the directory on screen. The container
/// measures itself again once it is painted, so the next frame lays the tiles
/// out at the width the window now has.
fn heat_map(view: &Workspace, heat: &Heat, cx: &Context<Workspace>) -> Div {
    let width = view
        .page_bounds()
        .map_or(600.0, |bounds| f32::from(bounds.size.width));
    let cell = view.page_bounds_cell();
    let max = heat
        .tiles
        .iter()
        .map(|tile| tile.commits)
        .max()
        .unwrap_or(0);
    let weights: Vec<(&DirectoryHeat, u64)> = heat
        .tiles
        .iter()
        .map(|tile| (tile, u64::from(tile.commits).max(1)))
        .collect();
    let tiles = treemap::squarify(&weights, width, TREEMAP_HEIGHT);
    div()
        .flex_none()
        .relative()
        .w_full()
        .h(px(TREEMAP_HEIGHT))
        .overflow_hidden()
        .rounded(px(4.0))
        .border_1()
        .border_color(theme::border())
        .on_children_prepainted(move |bounds, _window, _cx| {
            if let Some(first) = bounds.first() {
                cell.set(Some(*first));
            }
        })
        .child(
            div()
                .relative()
                .size_full()
                .children(
                    tiles
                        .iter()
                        .enumerate()
                        .map(|(position, tile)| heat_tile(position, tile, max, cx)),
                )
                .when(heat.tiles.is_empty(), |this| {
                    this.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .right_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(theme::hint("No directories to map.")),
                    )
                }),
        )
}

/// One rectangle of the heat map, sized and placed by the layout, colored by
/// its share of the busiest directory, and zooming into its directory.
fn heat_tile(
    position: usize,
    tile: &Tile<&DirectoryHeat>,
    max: u32,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let share = share_of(tile.item.commits, max);
    let text = tile_text(tile.width, tile.height);
    let path = tile.item.path.clone();
    div()
        .id(("stats-tile", position))
        .absolute()
        .left(px(tile.x + TILE_GAP / 2.0))
        .top(px(tile.y + TILE_GAP / 2.0))
        .w(px((tile.width - TILE_GAP).max(1.0)))
        .h(px((tile.height - TILE_GAP).max(1.0)))
        .rounded(px(2.0))
        .bg(heat_color(share))
        .overflow_hidden()
        .cursor_pointer()
        .on_click(cx.listener(move |view, _, _, cx| view.zoom_heat_into(path.clone(), cx)))
        .child(tile_text_view(tile.item, text, share))
}

/// The label of one tile, while the rectangle is big enough to carry it.
fn tile_text_view(heat: &DirectoryHeat, text: TileText, share: f32) -> Div {
    let color = tile_text_color(share);
    let label = heat_label(&heat.path);
    match text {
        TileText::Full => div()
            .absolute()
            .left_0()
            .top_0()
            .right_0()
            .bottom_0()
            .p_1()
            .flex()
            .flex_col()
            .gap_0p5()
            .overflow_hidden()
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(10.0))
                    .line_height(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .child(label),
            )
            .child(
                div()
                    .text_size(px(9.0))
                    .line_height(px(11.0))
                    .text_color(color)
                    .child(heat.commits.to_string()),
            ),
        TileText::Label => div()
            .absolute()
            .left_0()
            .top_0()
            .right_0()
            .bottom_0()
            .px_1()
            .flex()
            .items_center()
            .overflow_hidden()
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(9.5))
                    .line_height(px(12.0))
                    .text_color(color)
                    .child(label),
            ),
        TileText::None => div(),
    }
}

// --- the strips ------------------------------------------------------------

/// Why the last statistic failed, until the next one replaces it.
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
        .child(theme::caption("COULD NOT READ THE STATISTICS").text_color(theme::danger()))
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

// --- the pieces the tests read ---------------------------------------------

/// `N commits` with the noun in its plural, so one reads as one.
fn counted(count: usize, what: &str) -> String {
    if count == 1 {
        format!("1 {what}")
    } else {
        format!("{count} {what}s")
    }
}

/// The one line the page opens with: the counts and the lines the walk read.
fn summary_line(answer: &Stats) -> String {
    format!(
        "{} \u{b7} {} \u{b7} {} \u{b7} +{} \u{2212}{} lines",
        counted(answer.commits, "commit"),
        counted(answer.merges, "merge"),
        counted(answer.by_author.len(), "author"),
        answer.lines_added,
        answer.lines_removed
    )
}

/// `2026-01-02 – 2026-12-26`, the dates alone; `None` while either end is
/// missing, and one date when the whole range is a single day.
fn range_line(first: Option<&str>, last: Option<&str>) -> Option<String> {
    let first = date_part(first?);
    let last = date_part(last?);
    if first == last {
        Some(first)
    } else {
        Some(format!("{first} \u{2013} {last}"))
    }
}

/// The day an instant was committed on, before the clock and the offset.
fn date_part(iso: &str) -> String {
    iso.split('T').next().unwrap_or_default().to_owned()
}

/// The percent of all commits one author holds, rounded to a whole percent.
fn author_percent(commits: u32, total: u32) -> String {
    if total == 0 {
        return "0%".to_owned();
    }
    format!(
        "{}%",
        (u64::from(commits) * 100 + u64::from(total) / 2) / u64::from(total)
    )
}

/// `count` over `most`, the share a bar's width, a bar's height or a tile's
/// color takes; none when there is no most to share.
fn share_of(count: u32, most: u32) -> f32 {
    if most == 0 {
        return 0.0;
    }
    (count as f32 / most as f32).clamp(0.0, 1.0)
}

/// The height of one bar of a chart: its share of the busiest bucket, and a
/// pixel for the buckets that hold nothing, so they still show.
fn bar_height(count: u32, largest: u32) -> f32 {
    (share_of(count, largest) * BAR_MAX_HEIGHT).max(1.0)
}

/// The last months of the range, however long it reaches back.
fn months_shown(by_month: &[MonthCount]) -> &[MonthCount] {
    let from = by_month.len().saturating_sub(MONTH_BARS);
    &by_month[from..]
}

/// `Jan 24` for January 2024: the month and the year's last two digits.
fn month_label(year: i32, month: u8) -> String {
    let name = MONTHS
        .get(usize::from(month).saturating_sub(1))
        .copied()
        .unwrap_or("?");
    format!("{name} {:02}", year.rem_euclid(100))
}

/// `00` for the hours a chart labels, `None` for the rest.
fn hour_label(hour: usize) -> Option<String> {
    hour.is_multiple_of(6).then(|| format!("{hour:02}"))
}

/// What the page says while Git reads the numbers it waits for.
fn reading_message(over: StatsOver, span: StatsSpan) -> String {
    format!(
        "Reading the statistics of {} over {} \u{2026}",
        scope_words(over),
        span_words(span)
    )
}

fn scope_words(over: StatsOver) -> &'static str {
    match over {
        StatsOver::Branch => "the current branch",
        StatsOver::All => "all branches",
    }
}

fn span_words(span: StatsSpan) -> &'static str {
    match span {
        StatsSpan::All => "all time",
        StatsSpan::Year => "the last 12 months",
        StatsSpan::Month => "the last 30 days",
        StatsSpan::Week => "the last 7 days",
    }
}

/// The directories a breadcrumb walks through, the path to zoom into with the
/// name shown, from the first component to the directory itself.
fn breadcrumb_paths(directory: &str) -> Vec<(String, String)> {
    let mut walked = Vec::new();
    let mut path = String::new();
    for part in directory.split('/').filter(|part| !part.is_empty()) {
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(part);
        walked.push((path.clone(), part.to_string()));
    }
    walked
}

/// The name a tile shows: the last component of its path, which at the root is
/// the whole path.
fn heat_label(path: &str) -> String {
    path.rsplit('/').next().unwrap_or_default().to_owned()
}

/// What a tile shows: its label and its count when it is large enough, the
/// label alone while it is small, and nothing but the color when it is tiny.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TileText {
    Full,
    Label,
    None,
}

fn tile_text(width: f32, height: f32) -> TileText {
    if width >= TILE_FULL_WIDTH && height >= TILE_FULL_HEIGHT {
        TileText::Full
    } else if width >= TILE_LABEL_WIDTH && height >= TILE_LABEL_HEIGHT {
        TileText::Label
    } else {
        TileText::None
    }
}

/// The color of one tile: the soft accent for the coolest and the accent for
/// the hottest, blended by the share of commits it holds.
fn heat_color(share: f32) -> Hsla {
    blend(theme::accent_soft(), theme::accent(), share)
}

/// The two colors mixed by `t`, so a tile reads cooler the fewer commits hold.
fn blend(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    Hsla {
        h: from.h + (to.h - from.h) * t,
        s: from.s + (to.s - from.s) * t,
        l: from.l + (to.l - from.l) * t,
        a: from.a + (to.a - from.a) * t,
    }
}

/// The color a tile's text reads in: white on the hot end of the blend, the
/// app's own text on the light end.
fn tile_text_color(share: f32) -> Hsla {
    if share >= 0.5 {
        rgb(0xffffff).into()
    } else {
        theme::text()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_git::desktop::stats_ops::AuthorCount;

    fn month(index: i32, commits: u32) -> MonthCount {
        MonthCount {
            year: index.div_euclid(12),
            month: (index.rem_euclid(12) + 1) as u8,
            commits,
        }
    }

    fn author(commits: u32) -> AuthorCount {
        AuthorCount {
            name: "Ada".to_owned(),
            email: "ada@example.com".to_owned(),
            commits,
        }
    }

    #[test]
    fn the_summary_counts_and_says_the_lines() {
        let answer = Stats {
            commits: 12,
            merges: 2,
            by_author: vec![author(5), author(3), author(4)],
            lines_added: 400,
            lines_removed: 55,
            ..Stats::default()
        };
        assert_eq!(
            summary_line(&answer),
            "12 commits \u{b7} 2 merges \u{b7} 3 authors \u{b7} +400 \u{2212}55 lines"
        );
        let single = Stats {
            commits: 1,
            by_author: vec![author(1)],
            ..Stats::default()
        };
        assert_eq!(
            summary_line(&single),
            "1 commit \u{b7} 0 merges \u{b7} 1 author \u{b7} +0 \u{2212}0 lines"
        );
    }

    #[test]
    fn the_range_names_the_dates_alone() {
        assert_eq!(
            range_line(
                Some("2026-01-02T08:00:00+01:00"),
                Some("2026-12-26T13:18:26+08:00")
            )
            .as_deref(),
            Some("2026-01-02 \u{2013} 2026-12-26")
        );
        assert_eq!(
            range_line(Some("2026-05-05T10:00:00Z"), Some("2026-05-05T20:00:00Z")).as_deref(),
            Some("2026-05-05"),
            "one day, one date"
        );
        assert_eq!(range_line(None, Some("2026-01-01")), None);
        assert_eq!(range_line(Some("2026-01-01"), None), None);
        assert_eq!(date_part("2026-01-02T08:00:00+01:00"), "2026-01-02");
        assert_eq!(date_part("2026-01-02"), "2026-01-02");
        assert_eq!(date_part(""), "");
    }

    #[test]
    fn the_percent_rounds_half_up_and_the_share_takes_the_largest() {
        assert_eq!(author_percent(25, 100), "25%");
        assert_eq!(author_percent(1, 3), "33%");
        assert_eq!(author_percent(2, 3), "67%");
        assert_eq!(author_percent(0, 4), "0%");
        assert_eq!(author_percent(5, 0), "0%");
        assert_eq!(share_of(5, 10), 0.5);
        assert_eq!(share_of(10, 10), 1.0);
        assert_eq!(share_of(12, 10), 1.0, "never wider than the busiest");
        assert_eq!(share_of(0, 0), 0.0);
    }

    #[test]
    fn a_bar_grows_to_its_share_and_an_empty_one_stays_a_stub() {
        assert_eq!(bar_height(10, 10), BAR_MAX_HEIGHT);
        assert_eq!(bar_height(5, 10), BAR_MAX_HEIGHT / 2.0);
        assert_eq!(bar_height(0, 10), 1.0);
        assert_eq!(bar_height(7, 0), 1.0, "no chart without a busiest bucket");
    }

    #[test]
    fn the_month_chart_labels_and_takes_the_last_months() {
        assert_eq!(month_label(2024, 1), "Jan 24");
        assert_eq!(month_label(2026, 12), "Dec 26");
        assert_eq!(month_label(2000, 3), "Mar 00");
        let by_month: Vec<MonthCount> = (0..30).map(|step| month(2024 * 12 + step, 0)).collect();
        let shown = months_shown(&by_month);
        assert_eq!(shown.len(), MONTH_BARS);
        assert_eq!(shown[0].year, 2024);
        assert_eq!(shown[0].month, 7, "2024-07 is the oldest of the last 24");
        assert_eq!(shown.last().unwrap().year, 2026);
        assert_eq!(shown.last().unwrap().month, 6);
        let few: Vec<MonthCount> = (0..5).map(|step| month(2026 * 12 + step, 1)).collect();
        assert_eq!(months_shown(&few).len(), 5);
        assert!(months_shown(&[]).is_empty());
    }

    #[test]
    fn the_hour_chart_labels_every_six_hours() {
        assert_eq!(hour_label(0).as_deref(), Some("00"));
        assert_eq!(hour_label(6).as_deref(), Some("06"));
        assert_eq!(hour_label(18).as_deref(), Some("18"));
        assert_eq!(hour_label(9), None);
    }

    #[test]
    fn the_breadcrumb_walks_each_component() {
        assert_eq!(breadcrumb_paths(""), Vec::<(String, String)>::new());
        assert_eq!(
            breadcrumb_paths("src"),
            [("src".to_owned(), "src".to_owned())]
        );
        assert_eq!(
            breadcrumb_paths("src/desktop"),
            [
                ("src".to_owned(), "src".to_owned()),
                ("src/desktop".to_owned(), "desktop".to_owned())
            ]
        );
        assert_eq!(breadcrumb_paths("src/"), breadcrumb_paths("src"));
    }

    #[test]
    fn a_tiles_label_is_its_last_component() {
        assert_eq!(heat_label("src/desktop"), "desktop");
        assert_eq!(heat_label("src"), "src");
        assert_eq!(heat_label(""), "");
    }

    #[test]
    fn a_tile_labels_by_its_size() {
        assert_eq!(tile_text(60.0, 30.0), TileText::Full);
        assert_eq!(tile_text(40.0, 18.0), TileText::Full);
        assert_eq!(tile_text(39.0, 30.0), TileText::Label);
        assert_eq!(tile_text(60.0, 17.9), TileText::Label);
        assert_eq!(tile_text(18.0, 12.0), TileText::Label);
        assert_eq!(tile_text(17.0, 12.0), TileText::None);
        assert_eq!(tile_text(60.0, 11.0), TileText::None);
        assert_eq!(tile_text(0.0, 0.0), TileText::None);
    }

    #[test]
    fn the_reading_message_says_what_it_waits_for() {
        assert_eq!(
            reading_message(StatsOver::Branch, StatsSpan::Week),
            "Reading the statistics of the current branch over the last 7 days \u{2026}"
        );
        assert_eq!(
            reading_message(StatsOver::All, StatsSpan::All),
            "Reading the statistics of all branches over all time \u{2026}"
        );
    }
}
