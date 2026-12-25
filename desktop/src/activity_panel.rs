//! The activity strip at the bottom of the window and the list it expands to:
//! every fetch and clone the app runs, with its progress, its cancel and its
//! outcome. The list itself is [`crate::activity`] and the jobs are the app's
//! ([`crate::activity_jobs`]): closing this list stops nothing, and a cancel
//! goes to the Git process. Every line shown here was sanitized where it
//! entered the log, so no address reaches the panel.

use std::time::Instant;

use gpui::{Context, Div, div, prelude::*, px};

use crate::activity::{Activity, ActivityLog, ActivityState, elapsed_text};
use crate::settings::AUTO_FETCH_CHOICES;
use crate::theme;
use crate::workspace::Workspace;

/// Height of the strip.
const STRIP_HEIGHT: f32 = 28.0;
/// Height the list is cut at, scrolled beyond.
const LIST_HEIGHT: f32 = 360.0;

/// The strip: the live job and its progress — or the last outcome — and the
/// button that shows the list. `None` while the app ran nothing yet.
pub(crate) fn render_activity_bar(view: &Workspace, cx: &Context<Workspace>) -> Option<Div> {
    let log = view.app().read(cx).activity();
    let text = strip_text(log)?;
    Some(
        div()
            .flex_none()
            .h(px(STRIP_HEIGHT))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .bg(theme::topbar())
            .border_t_1()
            .border_color(theme::border())
            .child(theme::hint(text))
            .child(div().flex_1())
            .child(theme::button(
                "activity-toggle",
                if view.activity_open() {
                    "Hide"
                } else {
                    "Activity"
                },
                false,
                cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_activity(cx)),
            )),
    )
}

/// What the strip says: the job Git is running — the newest of them, `Fetch
/// origin — Receiving objects 45%`, or a queued one when none runs — and how
/// many more are live; or, with nothing live, the newest job's outcome.
fn strip_text(log: &ActivityLog) -> Option<String> {
    let live = log
        .items()
        .iter()
        .find(|activity| {
            matches!(
                activity.state,
                ActivityState::Running | ActivityState::Cancelling
            )
        })
        .or_else(|| {
            log.items()
                .iter()
                .find(|activity| !activity.state.is_terminal())
        });
    let (activity, status) = match live {
        Some(activity) => {
            let more = log.live_count() - 1;
            let mut status = log.status_text(activity);
            if more > 0 {
                status.push_str(&format!(" \u{b7} {more} more"));
            }
            (activity, status)
        }
        None => {
            let activity = log.items().first()?;
            let status = activity
                .summary
                .as_deref()
                .map(str::to_owned)
                .unwrap_or_else(|| log.status_text(activity));
            (activity, status)
        }
    };
    Some(format!("{} \u{2014} {status}", log.label(activity)))
}

/// The list over the content while it is expanded: the automatic fetch
/// setting, the jobs newest first with their detail, cancel and retry, and the
/// finished ones to clear.
pub(crate) fn render_activity_list(view: &Workspace, cx: &Context<Workspace>) -> Option<Div> {
    if !view.activity_open() {
        return None;
    }
    let app = view.app().read(cx);
    let log = app.activity();
    let minutes = app.settings().auto_fetch_minutes;
    let finished = log
        .items()
        .iter()
        .any(|activity| activity.state.is_terminal());
    let expanded = view.activity_expanded();
    let mut list = div()
        .absolute()
        .left_0()
        .right_0()
        .bottom(px(STRIP_HEIGHT))
        .max_h(px(LIST_HEIGHT))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_t_1()
        .border_color(theme::border())
        .shadow_lg()
        .child(header(minutes, finished, cx))
        .child(
            div()
                .id("activity-rows")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .py(px(4.0))
                .children(
                    log.items()
                        .iter()
                        .map(|activity| row(activity, log, expanded == Some(activity.id), cx)),
                ),
        );
    if log.items().is_empty() {
        list = list.child(
            div()
                .flex_none()
                .px_3()
                .py_3()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme::text_muted())
                .child("Nothing ran yet; a fetch or a clone shows up here."),
        );
    }
    Some(list)
}

/// The first row: the title, the automatic fetch choices, and clearing the
/// finished jobs.
fn header(minutes: Option<u32>, finished: bool, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .px_3()
        .py_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(theme::border())
        .child(theme::caption("Activity"))
        .child(theme::hint("Fetch every:"))
        .children(
            AUTO_FETCH_CHOICES
                .iter()
                .enumerate()
                .map(|(index, choice)| interval_choice(index, *choice, minutes, cx)),
        )
        .child(div().flex_1())
        .child(chip_button(
            "activity-clear",
            "Clear finished",
            finished,
            cx.listener(|view: &mut Workspace, _, _, cx| view.clear_finished_activities(cx)),
        ))
}

/// How a choice of the automatic fetch interval reads.
fn interval_label(minutes: Option<u32>) -> String {
    match minutes {
        None => "Off".to_string(),
        Some(60) => "1 h".to_string(),
        Some(minutes) => format!("{minutes} min"),
    }
}

/// One interval choice; the current one is marked.
fn interval_choice(
    index: usize,
    choice: Option<u32>,
    current: Option<u32>,
    cx: &Context<Workspace>,
) -> gpui::Stateful<Div> {
    let chosen = choice == current;
    let minutes = choice;
    div()
        .id(("activity-interval", index))
        .px_2()
        .py(px(2.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .map(|chip| {
            if chosen {
                chip.bg(theme::accent()).text_color(gpui::rgb(0xffffff))
            } else {
                chip.bg(theme::chip())
                    .text_color(theme::text())
                    .hover(|style| style.bg(theme::hover()))
            }
        })
        .on_click(
            cx.listener(move |view: &mut Workspace, _, _, cx| view.set_auto_fetch(minutes, cx)),
        )
        .child(interval_label(choice))
}

/// One job: what it is, of which repository, how it goes and how long, the
/// buttons that act on it, and under it its last line — or every line while
/// expanded — and why it failed.
fn row(
    activity: &Activity,
    log: &ActivityLog,
    expanded: bool,
    cx: &Context<Workspace>,
) -> gpui::Stateful<Div> {
    let state = activity.state;
    let status = log.status_text(activity);
    let elapsed = elapsed_text(
        activity.started_at.unwrap_or(activity.enqueued_at),
        activity.finished_at.unwrap_or_else(Instant::now),
    );
    let live = !state.is_terminal();
    let id = activity.id;
    let lines: Vec<&String> = if expanded {
        activity.detail.iter().collect()
    } else {
        activity.detail.last().into_iter().collect()
    };
    let mut row = div()
        .id(("activity-row", id))
        .flex_none()
        .px_3()
        .py(px(4.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(
            cx.listener(move |view: &mut Workspace, _: &gpui::ClickEvent, _, cx| {
                view.toggle_activity_detail(id, cx)
            }),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(marker(state))
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(16.0))
                        .text_color(theme::text())
                        .child(log.label(activity)),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(theme::text_muted())
                        .child(activity.repo_label.clone()),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .text_color(state_color(state))
                        .child(status),
                )
                .children(activity.summary.as_deref().map(|summary| {
                    div()
                        .text_size(px(11.5))
                        .line_height(px(15.0))
                        .text_color(theme::text_muted())
                        .child(summary.to_owned())
                }))
                .child(
                    div()
                        .text_size(px(11.0))
                        .line_height(px(15.0))
                        .text_color(theme::text_faint())
                        .child(elapsed),
                )
                .children(live.then(|| {
                    chip_button(
                        "activity-cancel",
                        if state == ActivityState::Cancelling {
                            "Stopping\u{2026}"
                        } else {
                            "Cancel"
                        },
                        state != ActivityState::Cancelling,
                        cx.listener(move |view: &mut Workspace, _, _, cx| {
                            view.cancel_activity(id, cx)
                        }),
                    )
                }))
                .children(log.retry(id).map(|_| {
                    chip_button(
                        "activity-retry",
                        "Retry",
                        true,
                        cx.listener(move |view: &mut Workspace, _, _, cx| {
                            view.retry_activity(id, cx)
                        }),
                    )
                })),
        );
    for line in lines {
        row = row.child(detail_line(line, expanded));
    }
    if let Some(failure) = &activity.failure {
        row = row.child(detail_line(&failure.message, false)).child(
            div()
                .flex_none()
                .pl(px(22.0))
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::text_faint())
                .child(failure.hint.clone()),
        );
    }
    row
}

/// A line of detail, cut to one row unless the activity is expanded.
fn detail_line(line: &str, expanded: bool) -> Div {
    let text = div()
        .flex_none()
        .pl(px(22.0))
        .text_size(px(11.0))
        .line_height(px(15.0))
        .font_family(MONO.to_string())
        .text_color(theme::text_muted());
    if expanded {
        text.child(line.to_owned())
    } else {
        text.truncate().child(line.to_owned())
    }
}

/// The color of a state: running is the accent, stopping a warning, each
/// outcome its own.
fn state_color(state: ActivityState) -> gpui::Hsla {
    match state {
        ActivityState::Queued => theme::text_muted(),
        ActivityState::Running => theme::accent(),
        ActivityState::Cancelling => theme::warning(),
        ActivityState::Succeeded => theme::success(),
        ActivityState::Failed => theme::danger(),
        ActivityState::Cancelled => theme::text_muted(),
    }
}

/// The dot before a job, in the color of its state.
fn marker(state: ActivityState) -> Div {
    div()
        .flex_none()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(state_color(state))
        .child(match state {
            ActivityState::Queued | ActivityState::Cancelled => "\u{25cb}",
            _ => "\u{25cf}",
        })
}

/// A small button, or a muted one that does nothing while `enabled` is
/// `false`.
fn chip_button(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py(px(2.0))
        .rounded(px(4.0))
        .text_size(px(11.0))
        .line_height(px(15.0))
        .map(|button| {
            if enabled {
                button
                    .bg(theme::chip())
                    .text_color(theme::text())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::hover()))
            } else {
                button.bg(theme::chip()).text_color(theme::text_faint())
            }
        })
        .on_click(on_click)
        .child(label)
}

/// The font of a line of detail.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::activity::{ActivityKind, ActivityLog, ProgressLine};

    #[test]
    fn an_interval_reads_as_off_minutes_or_an_hour() {
        assert_eq!(interval_label(None), "Off");
        assert_eq!(interval_label(Some(1)), "1 min");
        assert_eq!(interval_label(Some(30)), "30 min");
        assert_eq!(interval_label(Some(60)), "1 h");
    }

    #[test]
    fn the_strip_follows_the_live_job_and_counts_the_rest() {
        let mut log = ActivityLog::default();
        let now = Instant::now();
        assert_eq!(strip_text(&log), None, "nothing ran, nothing shows");
        let done = log.enqueue(
            ActivityKind::Fetch {
                all: false,
                automatic: false,
            },
            "kit",
            None,
            Some("origin".to_owned()),
            now,
        );
        assert!(log.start(done, now));
        assert!(log.finish(done, Ok(Some("2 updates".to_owned())), now));
        assert_eq!(
            strip_text(&log),
            Some("Fetch origin \u{2014} 2 updates".to_owned())
        );
        let running = log.enqueue(ActivityKind::Clone, "kit", None, None, now);
        assert!(log.start(running, now));
        log.progress(
            running,
            ProgressLine {
                phase: "Receiving objects".to_owned(),
                percent: Some(45),
                detail: None,
            },
        );
        assert_eq!(
            strip_text(&log),
            Some("Clone kit \u{2014} Receiving objects 45%".to_owned()),
            "a live job goes before a finished one"
        );
        log.enqueue(
            ActivityKind::Fetch {
                all: true,
                automatic: true,
            },
            "kit",
            None,
            None,
            now,
        );
        assert_eq!(
            strip_text(&log),
            Some("Clone kit \u{2014} Receiving objects 45% \u{b7} 1 more".to_owned())
        );
        assert!(log.finish(running, Ok(None), now));
        assert_eq!(
            strip_text(&log),
            Some("Fetch all remotes (auto) \u{2014} Queued".to_owned()),
            "the newest live job is the one named"
        );
    }
}
