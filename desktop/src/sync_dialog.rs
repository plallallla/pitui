//! The push and pull dialogs over the workspace; [`crate::sync_dialogs`] holds
//! what they say and [`crate::workspace`] runs the Git. The push dialog lists
//! the branches and the tags in Git's own words from the dry run — a row that
//! would rewrite the remote goes through only when the protection is ticked,
//! and the lease names the commit the remote has to be at — and the pull
//! dialog names the strategy and the autostash before the pull runs. Esc
//! closes; Enter pushes, pulls, or closes the result that stayed on screen; a
//! press outside the panel closes too.

use gpui::{
    Context, Div, FontWeight, Hsla, KeyDownEvent, Keystroke, MouseDownEvent, Stateful, Window, div,
    prelude::*, px, rgb,
};
use pitui_git::desktop::sync_ops::{PullStrategy, PushOutcome};

use crate::changes::toggle;
use crate::ref_dialog::action_button;
use crate::sync_dialogs::{PullDraft, PushDraft, PushRow, SyncPhase, outcome_text};
use crate::theme;
use crate::workspace::Workspace;

/// Width of the push panel: a row names two refs and what Git says of them.
const PUSH_WIDTH: f32 = 520.0;
/// Width of the pull panel.
const PULL_WIDTH: f32 = 480.0;
/// Height a panel is cut at; the rows scroll beyond their own.
const PANEL_MAX_HEIGHT: f32 = 560.0;
/// Height the rows are cut at, scrolled beyond.
const LIST_HEIGHT: f32 = 220.0;

/// The font of a ref name or a commit id.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

/// Why the rows Git refuses need the protection, and what it does.
const PROTECTION_NOTE: &str = "Git refuses these rows without protection; the remote is rewritten only if it is still at the commit named here:";

/// What is left to do when Git stopped on a conflict.
const CONFLICT_NOTE: &str = "Git stopped on a conflict; the operation strip under the toolbar has the continue and abort commands.";

/// The push dialog over the window while it is open; `None` when it is closed.
/// Neither dialog has a text field, so the window is the one the workspace
/// renders into and nothing here reads it.
pub(crate) fn render_push_dialog(
    view: &Workspace,
    _window: &Window,
    cx: &Context<Workspace>,
) -> Option<Div> {
    let draft = view.push()?;
    Some(push_render(draft, view, cx))
}

/// The pull dialog over the window while it is open; `None` when it is closed.
pub(crate) fn render_pull_dialog(
    view: &Workspace,
    _window: &Window,
    cx: &Context<Workspace>,
) -> Option<Div> {
    let draft = view.pull()?;
    Some(pull_render(draft, view, cx))
}

/// The backdrop and the panel of the push dialog.
fn push_render(draft: &PushDraft, view: &Workspace, cx: &Context<Workspace>) -> Div {
    backdrop(push_panel(draft, view, cx))
}

/// The backdrop and the panel of the pull dialog.
fn pull_render(draft: &PullDraft, view: &Workspace, cx: &Context<Workspace>) -> Div {
    backdrop(pull_panel(draft, view, cx))
}

/// The backdrop over the window, with the panel centred on it. A press
/// outside the panel closes, and the backdrop keeps everything beneath it
/// from taking the pointer.
fn backdrop(panel: Stateful<Div>) -> Div {
    div()
        .key_context("SyncDialog")
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(0x1d1d1f).alpha(0.35))
        .occlude()
        .child(panel)
}

/// The title, the rows and the answers. The panel holds the focus of the
/// dialog, so Enter reaches it; the title says Git is still asked.
fn push_panel(draft: &PushDraft, view: &Workspace, cx: &Context<Workspace>) -> Stateful<Div> {
    let focus = view.sync_focus();
    let title = if draft.phase == SyncPhase::Planning {
        format!("{} \u{2026}", draft.title())
    } else {
        draft.title()
    };
    div()
        .id("push-dialog")
        .key_context("SyncDialog")
        .flex_none()
        .w(px(PUSH_WIDTH))
        .max_h(px(PANEL_MAX_HEIGHT))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(8.0))
        .shadow_lg()
        .track_focus(&focus)
        .on_mouse_down_out(
            cx.listener(|view: &mut Workspace, _: &MouseDownEvent, window, cx| {
                view.close_push(window, cx)
            }),
        )
        .on_key_down(
            cx.listener(|view: &mut Workspace, event: &KeyDownEvent, window, cx| {
                if is_plain_enter(&event.keystroke) {
                    match view
                        .push()
                        .map(|draft| enter_on(draft.phase, draft.can_push()))
                    {
                        Some(Enter::Confirm) => view.start_push(cx),
                        Some(Enter::Close) => view.close_push(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }
            }),
        )
        .child(title_line(title))
        .child(divider())
        .child(push_body(draft, cx))
        .child(divider())
        .children(draft.error.as_deref().map(error_line))
        .child(push_answers(draft, view, cx))
}

/// The title, the strategy and the answers; the panel holds the focus of the
/// dialog, so Enter reaches it.
fn pull_panel(draft: &PullDraft, view: &Workspace, cx: &Context<Workspace>) -> Stateful<Div> {
    let focus = view.sync_focus();
    div()
        .id("pull-dialog")
        .key_context("SyncDialog")
        .flex_none()
        .w(px(PULL_WIDTH))
        .max_h(px(PANEL_MAX_HEIGHT))
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(8.0))
        .shadow_lg()
        .track_focus(&focus)
        .on_mouse_down_out(
            cx.listener(|view: &mut Workspace, _: &MouseDownEvent, window, cx| {
                view.close_pull(window, cx)
            }),
        )
        .on_key_down(
            cx.listener(|view: &mut Workspace, event: &KeyDownEvent, window, cx| {
                if is_plain_enter(&event.keystroke) {
                    match view
                        .pull()
                        .map(|draft| enter_on(draft.phase, draft.can_pull()))
                    {
                        Some(Enter::Confirm) => view.start_pull(cx),
                        Some(Enter::Close) => view.close_pull(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }
            }),
        )
        .child(title_line(draft.title()))
        .child(divider())
        .child(pull_body(draft, cx))
        .child(divider())
        .children(draft.error.as_deref().map(error_line))
        .child(pull_answers(draft, view, cx))
}

/// The title of a panel.
fn title_line(title: String) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .pt(px(14.0))
        .pb(px(10.0))
        .text_size(px(13.0))
        .line_height(px(18.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text())
        .child(title)
}

fn divider() -> Div {
    div().flex_none().w_full().h(px(1.0)).bg(theme::border())
}

/// Why Git refused, in its own words.
fn error_line(error: &str) -> Div {
    line(error, theme::danger()).py(px(8.0))
}

/// One sentence of the body, in the colour it reads in.
fn line(text: impl Into<String>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(2.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(color)
        .child(text.into())
}

/// One line of the body in the font of a ref name or a commit id.
fn mono_line(text: impl Into<String>, color: Hsla) -> Div {
    line(text, color).font_family(MONO.to_string())
}

/// One piece of a row, in the font of a ref name; how it yields to the others
/// is the row's to say.
fn mono(text: String, color: Hsla) -> Div {
    div()
        .text_size(px(11.5))
        .line_height(px(16.0))
        .font_family(MONO.to_string())
        .text_color(color)
        .child(text)
}

/// What one row of the push dialog says, in the pieces that each take their
/// own colour.
struct RowText {
    /// `main → origin/main`.
    refs: String,
    /// `↑2 ↓1`; nothing when the branch is level with its upstream.
    counts: Option<String>,
    /// What Git says it would do or did, and the colour that reads in; the
    /// question itself while Git has not answered.
    outcome: (String, Hsla),
}

/// The row in pieces, so the refs, the counts and Git's words each read in
/// their own colour; joined with two spaces they are the row's line.
fn row_text(row: &PushRow, remote: &str) -> RowText {
    RowText {
        refs: format!("{} \u{2192} {}/{}", row.name, remote, row.to),
        counts: row.counts.clone(),
        outcome: match &row.outcome {
            Some(outcome) => {
                let mut text = outcome_text(outcome);
                if let Some(range) = &row.range {
                    text.push(' ');
                    text.push_str(range);
                }
                (text, outcome_color(outcome))
            }
            None => ("asking Git\u{2026}".to_string(), theme::text_faint()),
        },
    }
}

/// The colour of what Git says of one ref: a refusal is the danger, a rewrite
/// the warning, a ref already in place the faint one, and a move good news.
fn outcome_color(outcome: &PushOutcome) -> Hsla {
    match outcome {
        PushOutcome::Rejected { .. } => theme::danger(),
        PushOutcome::Forced => theme::warning(),
        PushOutcome::UpToDate => theme::text_faint(),
        PushOutcome::New | PushOutcome::FastForward | PushOutcome::Deleted => theme::success(),
    }
}

/// The colour of the sentence that says how it went: good news, unless Git
/// refused or stopped.
fn verdict_color(went_wrong: bool) -> Hsla {
    if went_wrong {
        theme::danger()
    } else {
        theme::success()
    }
}

/// The rows with what Git says of them, the switches, and the lines that
/// explain a plan that is not ready to push. Once Git answered, the rows are
/// what the push did rather than what it would do. Nothing takes a click
/// while Git is still asked.
fn push_body(draft: &PushDraft, cx: &Context<Workspace>) -> Div {
    let done = draft.phase == SyncPhase::Done;
    let rows = if done {
        draft.result_rows()
    } else {
        draft.rows()
    };
    let clicks = takes_changes(draft.phase);
    let listed: Vec<Stateful<Div>> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| push_row(row, &draft.remote, index, !done, clicks, cx))
        .collect();
    div()
        .flex_none()
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .id("push-rows")
                .flex_none()
                .max_h(px(LIST_HEIGHT))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .children(listed),
        )
        .children(takes_changes(draft.phase).then(|| push_options(draft, cx)))
        .children(protection(draft, cx))
        .children(
            done.then(|| draft.result_summary())
                .filter(|summary| !summary.is_empty())
                .map(|summary| line(summary, verdict_color(draft.refused()))),
        )
        .children(
            draft
                .blocked_reason()
                .map(|reason| line(reason, theme::text_muted())),
        )
        .children(
            draft
                .refusal_hint()
                .map(|hint| line(hint, theme::warning())),
        )
        .children(
            draft
                .notes()
                .into_iter()
                .map(|note| theme::hint(note).flex_none()),
        )
}

/// Whether a dialog still takes changes: while the plan is on screen, never
/// while Git is asked for it nor once Git runs the job or answered.
fn takes_changes(phase: SyncPhase) -> bool {
    phase == SyncPhase::Ready
}

/// One row of the push dialog: the tick, the refs, and what Git says of them.
/// `picks` shows the tick — the result rows have none — and `clicks` lets a
/// press pick or unpick the row.
fn push_row(
    row: &PushRow,
    remote: &str,
    index: usize,
    picks: bool,
    clicks: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let text = row_text(row, remote);
    let color = if row.selected {
        theme::text()
    } else {
        theme::text_muted()
    };
    div()
        .id(format!("push-row-{index}"))
        .flex_none()
        .px(px(16.0))
        .py(px(3.0))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .when(clicks, |this| {
            this.cursor_pointer()
                .hover(|style| style.bg(theme::hover()))
                .on_click(cx.listener(move |view: &mut Workspace, _, _, cx| {
                    view.toggle_push_row(index, cx)
                }))
        })
        .children(picks.then(|| {
            div()
                .flex_none()
                .text_size(px(12.0))
                .line_height(px(16.0))
                .text_color(color)
                .child(if row.selected { "\u{2611}" } else { "\u{2610}" })
        }))
        .child(
            mono(text.refs, color)
                .flex_initial()
                .min_w(px(0.0))
                .truncate(),
        )
        .children(
            text.counts
                .map(|counts| mono(counts, theme::text_faint()).flex_none()),
        )
        .child(mono(text.outcome.0, text.outcome.1).flex_none())
}

/// Atomic and the tags that follow the branches: two switches, in one row
/// while there is room for both.
fn push_options(draft: &PushDraft, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .pt(px(6.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(toggle(
            "push-atomic",
            "Atomic: every ref or none",
            draft.atomic,
            cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_push_atomic(cx)),
        ))
        .child(toggle(
            "push-follow-tags",
            "Include annotated tags",
            draft.follow_tags,
            cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_push_tags(cx)),
        ))
}

/// The protection of the rows Git would refuse: why it is needed, the commit
/// each remote has to be at, and the switch that lets the push rewrite. Only
/// while the plan is on screen and something in it needs one.
fn protection(draft: &PushDraft, cx: &Context<Workspace>) -> Option<Div> {
    if !(draft.needs_lease() && draft.phase == SyncPhase::Ready) {
        return None;
    }
    Some(
        div()
            .flex_none()
            .pt(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(line(PROTECTION_NOTE, theme::warning()))
            .children(
                draft
                    .lease_lines()
                    .into_iter()
                    .map(|lease| mono_line(lease, theme::text())),
            )
            .child(div().flex_none().px(px(16.0)).pt(px(2.0)).child(toggle(
                "push-protected",
                "Protect: rewrite only at the named commits",
                draft.protected,
                cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_push_protected(cx)),
            ))),
    )
}

/// The answers, right-aligned: close while Git is asked, the push and close
/// once the plan is on screen, cancel and close while it runs, and the way
/// back to a plan once Git answered.
fn push_answers(draft: &PushDraft, view: &Workspace, cx: &Context<Workspace>) -> Div {
    let mut row = answers_row();
    if enter_on(draft.phase, draft.can_push()) == Enter::Confirm {
        row = row.child(theme::hint("enter pushes").flex_none());
    }
    match draft.phase {
        SyncPhase::Planning => {
            row = row
                .child(
                    theme::hint("asking Git\u{2026}")
                        .flex_none()
                        .text_color(theme::text_faint()),
                )
                .child(push_close(cx));
        }
        SyncPhase::Ready => {
            row = row
                .children(draft.again.then(|| fetch_again(cx)))
                .child(action_button(
                    "push-confirm",
                    "Push".to_string(),
                    draft.can_push(),
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.start_push(cx)),
                ))
                .child(push_close(cx));
        }
        SyncPhase::Running(id) => {
            row = row.child(status_line(view.sync_status(id, cx), "pushing\u{2026}"));
            if view.sync_cancellable(id, cx) {
                row = row.child(theme::button(
                    "push-cancel",
                    "Cancel",
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.cancel_push(cx)),
                ));
            } else {
                row = row.child(
                    theme::hint("Stopping\u{2026}")
                        .flex_none()
                        .text_color(theme::text_faint()),
                );
            }
            row = row.child(push_close(cx));
        }
        SyncPhase::Done => {
            row = row
                .children(draft.refused().then(|| fetch_again(cx)))
                .child(push_close(cx));
        }
    }
    row
}

/// The answers row, right-aligned, with the way out of the dialog named.
fn answers_row() -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(12.0))
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(8.0))
        .child(theme::hint("esc closes").flex_none())
}

/// What the activity list says of the push or the pull right now, and the
/// dialog's own word for it while the list says nothing yet.
fn status_line(status: Option<String>, fallback: &str) -> Div {
    theme::hint(status.unwrap_or_else(|| fallback.to_string())).flex_none()
}

/// Close, the answer of the push dialog in every phase: a push that started
/// goes on in the activity list.
fn push_close(cx: &Context<Workspace>) -> Stateful<Div> {
    theme::button(
        "push-close",
        "Close",
        false,
        cx.listener(|view: &mut Workspace, _, window, cx| view.close_push(window, cx)),
    )
}

/// Fetch the remote and ask again, after Git said it changed since the plan
/// was made or refused a row.
fn fetch_again(cx: &Context<Workspace>) -> Stateful<Div> {
    theme::button(
        "push-fetch-again",
        "Fetch again",
        false,
        cx.listener(|view: &mut Workspace, _, _, cx| view.refetch_push(cx)),
    )
}

/// What the strategy does, what happens to the local changes, the strategies
/// to pick from, the autostash, and what Git did.
fn pull_body(draft: &PullDraft, cx: &Context<Workspace>) -> Div {
    let changes = if draft.changes > 0 {
        theme::warning()
    } else {
        theme::text_muted()
    };
    div()
        .flex_none()
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(line(draft.strategy_text(), theme::text_muted()))
        // After the pull the count of changed paths is the one from before it.
        .children((draft.phase != SyncPhase::Done).then(|| line(draft.changes_text(), changes)))
        .child(strategies(draft, cx))
        .children(takes_changes(draft.phase).then(|| autostash(draft, cx)))
        .children(
            draft
                .result_lines()
                .into_iter()
                .enumerate()
                .map(|(index, text)| {
                    line(
                        text,
                        if index == 0 {
                            verdict_color(draft.stopped())
                        } else {
                            theme::text()
                        },
                    )
                }),
        )
        .children(
            draft
                .stopped()
                .then(|| line(CONFLICT_NOTE, theme::warning())),
        )
        .children(
            draft
                .report
                .iter()
                .flat_map(|report| report.notes.iter())
                .map(|note| theme::hint(note.clone()).flex_none()),
        )
}

/// The three strategies as one row of chips; the one picked reads in the
/// accent, and a press picks another while the pull has not started.
fn strategies(draft: &PullDraft, cx: &Context<Workspace>) -> Div {
    let clicks = takes_changes(draft.phase);
    div()
        .flex_none()
        .px(px(16.0))
        .pt(px(4.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(strategy_button(
            "pull-strategy-merge",
            PullStrategy::Merge,
            draft.strategy,
            clicks,
            cx,
        ))
        .child(strategy_button(
            "pull-strategy-rebase",
            PullStrategy::Rebase,
            draft.strategy,
            clicks,
            cx,
        ))
        .child(strategy_button(
            "pull-strategy-ff",
            PullStrategy::FastForwardOnly,
            draft.strategy,
            clicks,
            cx,
        ))
}

/// One strategy of the chooser, filled while it is the one picked; a label
/// only once the pull runs.
fn strategy_button(
    id: &'static str,
    strategy: PullStrategy,
    picked: PullStrategy,
    clicks: bool,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let chosen = strategy == picked;
    div()
        .id(id)
        .h(px(24.0))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .rounded(px(5.0))
        .text_size(px(11.5))
        .line_height(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .map(|button| {
            if chosen {
                button.bg(theme::accent_soft()).text_color(theme::accent())
            } else {
                button.bg(theme::chip()).text_color(theme::text_muted())
            }
        })
        .when(clicks, |button| {
            button
                .cursor_pointer()
                .when(!chosen, |button| {
                    button.hover(|style| style.bg(theme::hover()))
                })
                .on_click(cx.listener(move |view: &mut Workspace, _, _, cx| {
                    view.set_pull_strategy(strategy, cx)
                }))
        })
        .child(strategy_label(strategy))
}

/// The name of a strategy on its chip.
fn strategy_label(strategy: PullStrategy) -> &'static str {
    match strategy {
        PullStrategy::Merge => "Merge",
        PullStrategy::Rebase => "Rebase",
        PullStrategy::FastForwardOnly => "Fast-forward only",
    }
}

/// The autostash switch, under the strategies.
fn autostash(draft: &PullDraft, cx: &Context<Workspace>) -> Div {
    div().flex_none().px(px(16.0)).pt(px(2.0)).child(toggle(
        "pull-autostash",
        "Autostash: put the changes away and bring them back",
        draft.autostash,
        cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_pull_autostash(cx)),
    ))
}

/// The answers, right-aligned: the pull and close while the choice is open,
/// cancel and close while it runs, close on the result.
fn pull_answers(draft: &PullDraft, view: &Workspace, cx: &Context<Workspace>) -> Div {
    let mut row = answers_row();
    if enter_on(draft.phase, draft.can_pull()) == Enter::Confirm {
        row = row.child(theme::hint("enter pulls").flex_none());
    }
    match draft.phase {
        SyncPhase::Planning => row = row.child(pull_close(cx)),
        SyncPhase::Ready => {
            row = row
                .child(action_button(
                    "pull-confirm",
                    "Pull".to_string(),
                    draft.can_pull(),
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.start_pull(cx)),
                ))
                .child(pull_close(cx));
        }
        SyncPhase::Running(id) => {
            row = row.child(status_line(view.sync_status(id, cx), "pulling\u{2026}"));
            if view.sync_cancellable(id, cx) {
                row = row.child(theme::button(
                    "pull-cancel",
                    "Cancel",
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.cancel_pull(cx)),
                ));
            } else {
                row = row.child(
                    theme::hint("Stopping\u{2026}")
                        .flex_none()
                        .text_color(theme::text_faint()),
                );
            }
            row = row.child(pull_close(cx));
        }
        SyncPhase::Done => row = row.child(pull_close(cx)),
    }
    row
}

/// Close, the answer of the pull dialog in every phase: a pull that started
/// goes on in the activity list.
fn pull_close(cx: &Context<Workspace>) -> Stateful<Div> {
    theme::button(
        "pull-close",
        "Close",
        false,
        cx.listener(|view: &mut Workspace, _, window, cx| view.close_pull(window, cx)),
    )
}

/// What Enter does where a sync dialog is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enter {
    /// Nothing: Git is still asked or already runs, or the button is greyed.
    Nothing,
    /// What the filled button does.
    Confirm,
    /// Close, on a result that stayed on screen.
    Close,
}

/// Enter on a sync dialog: its action while the button takes a click, close on
/// the result, nothing while Git is asked or runs.
fn enter_on(phase: SyncPhase, can_confirm: bool) -> Enter {
    match phase {
        SyncPhase::Ready if can_confirm => Enter::Confirm,
        SyncPhase::Done => Enter::Close,
        SyncPhase::Planning | SyncPhase::Ready | SyncPhase::Running(_) => Enter::Nothing,
    }
}

/// Enter without a modifier: the plain key answers the dialog, and a modified
/// one keeps whatever the window does with it.
fn is_plain_enter(keystroke: &Keystroke) -> bool {
    keystroke.key == "enter"
        && !(keystroke.modifiers.platform
            || keystroke.modifiers.control
            || keystroke.modifiers.shift
            || keystroke.modifiers.alt)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pieces of a row, joined as the row writes them.
    fn joined(text: &RowText) -> String {
        let mut line = text.refs.clone();
        if let Some(counts) = &text.counts {
            line.push_str(&format!("  {counts}"));
        }
        line.push_str(&format!("  {}", text.outcome.0));
        line
    }

    fn row(outcome: Option<PushOutcome>) -> PushRow {
        PushRow {
            name: "main".to_string(),
            to: "main".to_string(),
            selected: true,
            counts: Some("\u{2191}2 \u{2193}1".to_string()),
            outcome,
            range: None,
        }
    }

    #[test]
    fn the_pieces_of_a_row_are_its_line() {
        let refused = row(Some(PushOutcome::Rejected {
            status: "rejected".to_string(),
            reason: Some("non-fast-forward".to_string()),
        }));
        let text = row_text(&refused, "origin");
        assert_eq!(text.refs, "main \u{2192} origin/main");
        assert_eq!(text.counts.as_deref(), Some("\u{2191}2 \u{2193}1"));
        assert_eq!(text.outcome.0, "rejected (non-fast-forward)");
        assert_eq!(joined(&text), refused.line("origin"));

        // The ids Git printed travel with what it says of the ref.
        let mut forced = row(Some(PushOutcome::Forced));
        forced.range = Some("a1b2c3d...d4e5f6a".to_string());
        let text = row_text(&forced, "origin");
        assert_eq!(
            text.outcome.0,
            "forced update, protected by the lease a1b2c3d...d4e5f6a"
        );
        assert_eq!(joined(&text), forced.line("origin"));

        // A row Git has not answered, and one with nothing to count.
        let asking = row(None);
        assert_eq!(row_text(&asking, "origin").outcome.0, "asking Git\u{2026}");
        assert_eq!(joined(&row_text(&asking, "origin")), asking.line("origin"));
        let mut bare = row(Some(PushOutcome::New));
        bare.counts = None;
        assert_eq!(row_text(&bare, "upstream").counts, None);
        assert_eq!(joined(&row_text(&bare, "upstream")), bare.line("upstream"));
    }

    #[test]
    fn what_git_says_of_a_ref_reads_in_its_own_colour() {
        let refused = PushOutcome::Rejected {
            status: "remote rejected".to_string(),
            reason: None,
        };
        assert_eq!(outcome_color(&refused), theme::danger());
        assert_eq!(
            row_text(&row(Some(refused)), "origin").outcome.1,
            theme::danger()
        );
        assert_eq!(outcome_color(&PushOutcome::Forced), theme::warning());
        assert_eq!(outcome_color(&PushOutcome::UpToDate), theme::text_faint());
        for moved in [
            PushOutcome::New,
            PushOutcome::FastForward,
            PushOutcome::Deleted,
        ] {
            assert_eq!(outcome_color(&moved), theme::success());
        }
        assert_eq!(
            row_text(&row(None), "origin").outcome.1,
            theme::text_faint()
        );
        assert_eq!(verdict_color(true), theme::danger());
        assert_eq!(verdict_color(false), theme::success());
    }

    #[test]
    fn enter_answers_only_while_the_button_takes_a_click() {
        assert_eq!(enter_on(SyncPhase::Ready, true), Enter::Confirm);
        assert_eq!(enter_on(SyncPhase::Ready, false), Enter::Nothing);
        assert_eq!(enter_on(SyncPhase::Done, false), Enter::Close);
        assert_eq!(enter_on(SyncPhase::Planning, true), Enter::Nothing);
        assert_eq!(enter_on(SyncPhase::Running(3), true), Enter::Nothing);
    }

    #[test]
    fn a_plain_enter_answers_and_a_modified_one_does_not() {
        assert!(is_plain_enter(
            &Keystroke::parse("enter").expect("a keystroke")
        ));
        for modified in ["cmd-enter", "ctrl-enter", "shift-enter", "alt-enter"] {
            assert!(!is_plain_enter(
                &Keystroke::parse(modified).expect("a keystroke")
            ));
        }
        assert!(!is_plain_enter(
            &Keystroke::parse("escape").expect("a keystroke")
        ));
    }

    #[test]
    fn the_dialog_takes_changes_only_while_the_plan_is_made() {
        assert!(!takes_changes(SyncPhase::Planning));
        assert!(takes_changes(SyncPhase::Ready));
        assert!(!takes_changes(SyncPhase::Running(1)));
        assert!(!takes_changes(SyncPhase::Done));
    }

    #[test]
    fn every_strategy_is_named_on_its_chip() {
        assert_eq!(strategy_label(PullStrategy::Merge), "Merge");
        assert_eq!(strategy_label(PullStrategy::Rebase), "Rebase");
        assert_eq!(
            strategy_label(PullStrategy::FastForwardOnly),
            "Fast-forward only"
        );
    }
}
