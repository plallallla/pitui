//! The body of the interactive rebase dialog, on its two pages. The list page
//! shows the steps in replay order — oldest first, as Git replays them — with
//! their verbs, the buttons that change the selection, the subject editor,
//! the switches and the commit under the selection; the review page sums up
//! what the answer would do. The model is [`crate::todo_dialogs`]: nothing
//! here decides anything, every change goes through the workspace, and the
//! Rebase button waits for what the model says. The list takes the focus when
//! the dialog opens, so the arrows act on it at once; the window's bindings
//! reach the focused list as actions, which is why the arrows are heard as
//! actions here and only Enter, which no binding claims, is read as a key.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Bounds, ClickEvent, Context, Div, DragMoveEvent, FontWeight, Hsla, KeyDownEvent, MouseButton,
    MouseUpEvent, Pixels, Stateful, Window, canvas, div, prelude::*, px, rgb,
};
use pitui_git::desktop::todo_ops::{TodoCommit, TodoPlan, TodoVerb};

use crate::details;
use crate::keys::{GoToParent, HunkNext, SelectNext, SelectPrev};
use crate::ref_actions::RefField;
use crate::ref_dialog::{action_button, check_row, field, greyed_check_row, note};
use crate::theme;
use crate::todo_dialogs::{TodoBlock, TodoDraft, TodoOption};
use crate::workspace::Workspace;

/// Height of one step row, and the gap between two.
const ROW_HEIGHT: f32 = 22.0;
const ROW_GAP: f32 = 1.0;
const ROW_PITCH: f32 = ROW_HEIGHT + ROW_GAP;
/// Rows the list shows before it scrolls: eight, so a usual branch is seen
/// whole and a long one keeps the switches in reach.
const LIST_ROWS: usize = 8;
const LIST_HEIGHT: f32 = LIST_ROWS as f32 * ROW_PITCH + 7.0;
/// Width of the verb chip column, so the ids and the subjects stand under one
/// another.
const VERB_WIDTH: f32 = 56.0;
/// Width of the abbreviated id column.
const OID_WIDTH: f32 = 62.0;
/// The most refs a row names before it counts the rest.
const MAX_REF_BADGES: usize = 2;
/// Height the preview is cut at, scrolled beyond.
const PREVIEW_HEIGHT: f32 = 96.0;

/// The font of an id.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

/// The verb buttons under the list, in Git's order, each with its id.
const VERBS: [(&str, TodoVerb); 6] = [
    ("ref-todo-pick", TodoVerb::Pick),
    ("ref-todo-edit", TodoVerb::Edit),
    ("ref-todo-reword", TodoVerb::Reword),
    ("ref-todo-squash", TodoVerb::Squash),
    ("ref-todo-fixup", TodoVerb::Fixup),
    ("ref-todo-drop", TodoVerb::Drop),
];

/// What a row hands the drag: the step it started from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StepDrag(usize);

/// The body of the dialog: the list page, or the review once Review was
/// pressed.
pub(crate) fn todo_body(
    draft: &TodoDraft,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    if draft.review {
        review_body(draft, cx)
    } else {
        list_body(draft, view, window, cx)
    }
}

/// The list page. A long plan scrolls the body, so the answers under it stay
/// in reach; the list scrolls inside the body past eight rows.
fn list_body(draft: &TodoDraft, view: &Workspace, window: &Window, cx: &Context<Workspace>) -> Div {
    let mut body = div()
        .id("ref-todo-body")
        .flex_auto()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note(draft.headline()))
        .children(draft.plan().map(|plan| note(base_line(plan))))
        .children(waiting_lines(draft).into_iter().map(problem_line))
        .child(step_list(draft, view, window, cx))
        .child(verb_buttons(draft, cx));
    if let Some(index) = draft.editing {
        body = body.child(subject_editor(draft, index, view, window, cx));
    } else {
        body = body.children(wanted_subject(draft, cx));
    }
    div().flex_auto().min_h(px(0.0)).flex().flex_col().child(
        body.child(switches(draft, view, window, cx))
            .child(preview(draft))
            .child(review_row(draft, cx)),
    )
}

/// The line naming where the replay starts. The base is what the commits come
/// after and never among them, so it is said here, or the root rebase says
/// that the list is the whole branch.
fn base_line(plan: &TodoPlan) -> String {
    match &plan.base {
        Some(base) => format!(
            "Replaying onto {} from {} \u{2014} the base itself is not in the list.",
            plan.onto_name,
            base.short()
        ),
        None if plan.onto_name.is_empty() => {
            "From the root commit: every commit of the branch is listed.".to_string()
        }
        None => format!(
            "From the root commit: every commit of the branch is listed, onto {}.",
            plan.onto_name
        ),
    }
}

/// Why the Rebase button waits, as sentences: what Git refused in the plan or
/// in the todo. The step wanting a subject is said with its button instead,
/// and reading or editing is no problem to state.
fn waiting_lines(draft: &TodoDraft) -> Vec<String> {
    if let Some(Err(sentence)) = &draft.plan {
        return vec![format!(
            "Git could not list the commits: {}",
            crate::ref_actions::first_sentence(sentence)
        )];
    }
    match draft.blocked() {
        Some(TodoBlock::Problem(problem)) => vec![problem.to_string()],
        Some(TodoBlock::BackupName(problem)) => vec![problem],
        _ => Vec::new(),
    }
}

/// The step `index` wants a subject and has none: the sentence saying so.
fn wants_subject_text(draft: &TodoDraft, index: usize) -> String {
    draft.wants_subject_line(index)
}

/// The line beside the Review button: what the order does to the count, once
/// the plan is here.
fn review_hint(draft: &TodoDraft) -> String {
    draft
        .review_lines()
        .first()
        .cloned()
        .unwrap_or_else(|| "The review sums up what the rebase will do.".to_string())
}

/// The detail of the Update refs switch: the branches `--update-refs` would
/// move, or why there is nothing to move.
fn update_refs_detail(dependents: &[String]) -> String {
    if dependents.is_empty() {
        "No other branch points at these commits, so there is nothing to move.".to_string()
    } else {
        format!("Also moves {}.", dependents.join(", "))
    }
}

/// The commits as they will be replayed, one line each: the verb, the short
/// id and the subject — the one written over the commit's own — for every
/// step that is kept; a dropped commit is not replayed, so it is not listed.
fn rewrite_lines(draft: &TodoDraft) -> Vec<String> {
    draft
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.verb != TodoVerb::Drop)
        .map(|(index, step)| {
            let short = draft
                .commit(index)
                .map(|commit| commit.short.as_str())
                .unwrap_or("");
            let subject = draft.subjects[index].clone().unwrap_or_else(|| {
                draft
                    .commit(index)
                    .map(|commit| commit.subject.clone())
                    .unwrap_or_default()
            });
            format!("{} {short} {subject}", step.verb.label())
        })
        .collect()
}

/// The message of a commit as the preview shows it: the subject over the body.
fn commit_message(commit: &TodoCommit) -> String {
    if commit.body.trim().is_empty() {
        commit.subject.clone()
    } else {
        format!("{}\n\n{}", commit.subject, commit.body.trim())
    }
}

/// Where a step dragged over row `index` lands: before it in the upper half,
/// after it in the lower — which, for the last row, is the end of the list.
fn drop_target(index: usize, bounds: &Bounds<Pixels>, y: Pixels) -> usize {
    if y < bounds.center().y {
        index
    } else {
        index + 1
    }
}

/// Whether dragging step `from` to `to` leaves it where it is — before or
/// after itself — so the list draws no landing line for it.
fn lands_in_place(from: usize, to: usize) -> bool {
    let lands = if to > from { to - 1 } else { to };
    lands == from
}

/// The steps in replay order in a box that scrolls past eight rows. The box
/// takes the dialog's focus: the arrow bindings reach it as actions, Enter is
/// read raw, and a row dragged reports where it would land through the
/// workspace, which drops it on release.
fn step_list(
    draft: &TodoDraft,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let focus = view.todo_focus();
    let ring = focus.is_focused(window);
    let drag = view.todo_drag();
    let chosen = draft.selected_rows();
    let subjects = draft.subjects();
    // The box's bounds as its own drag listener saw them this frame, so a row
    // scrolled under the box's edge takes no drop from outside the box.
    let box_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
    let rows: Vec<Stateful<Div>> = draft
        .steps
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let state = RowState {
                chosen: chosen.contains(&index),
                anchor: draft.selected == Some(index),
                ring,
                drag,
            };
            step_row(draft, index, &subjects[index], state, &box_bounds, cx)
        })
        .collect();
    let on_release =
        cx.listener(|view: &mut Workspace, _: &MouseUpEvent, _, cx| view.todo_drop(cx));
    div()
        .id("ref-todo-list")
        .key_context("TodoList")
        .track_focus(&focus)
        .relative()
        .flex_none()
        .max_h(px(LIST_HEIGHT))
        .min_h(px(ROW_HEIGHT + 7.0))
        .overflow_y_scroll()
        .p(px(4.0))
        .rounded(px(6.0))
        .bg(theme::chip())
        .flex()
        .flex_col()
        .gap(px(ROW_GAP))
        .on_action(cx.listener(|view: &mut Workspace, _: &SelectPrev, _, cx| {
            view.todo_move_selection(-1, cx)
        }))
        .on_action(cx.listener(|view: &mut Workspace, _: &SelectNext, _, cx| {
            view.todo_move_selection(1, cx)
        }))
        .on_action(cx.listener(|view: &mut Workspace, _: &GoToParent, _, cx| {
            view.todo_move_selection_by(-1, cx)
        }))
        .on_action(cx.listener(|view: &mut Workspace, _: &HunkNext, _, cx| {
            view.todo_move_selection_by(1, cx)
        }))
        .on_key_down(
            cx.listener(|view: &mut Workspace, event: &KeyDownEvent, window, cx| {
                view.todo_list_key(&event.keystroke, window, cx)
            }),
        )
        .on_drag_move({
            let box_bounds = box_bounds.clone();
            cx.listener(
                move |view: &mut Workspace, event: &DragMoveEvent<StepDrag>, _, cx| {
                    box_bounds.set(Some(event.bounds));
                    if !event.bounds.contains(&event.event.position) {
                        view.set_todo_drag(None, cx);
                    }
                },
            )
        })
        .when(draft.steps.is_empty(), |this| {
            this.child(placeholder(draft))
        })
        .children(rows)
        // The release is read by the window, since a drop can end over any
        // element; the listener has to be registered while painting.
        .child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    window.on_mouse_event(move |event: &MouseUpEvent, _, window, cx| {
                        if event.button == MouseButton::Left {
                            on_release(event, window, cx);
                        }
                    });
                },
            )
            .absolute(),
        )
}

/// How one row stands in the list this frame.
#[derive(Clone, Copy)]
struct RowState {
    /// In the selection — the selected step, or the range to `range_end`.
    chosen: bool,
    /// The selected step itself, where the keyboard acts.
    anchor: bool,
    /// Whether the list has the focus, so the ring around the anchor shows.
    ring: bool,
    /// The step being dragged and where it would land, while a drag is on.
    drag: Option<(usize, usize)>,
}

/// What the list says while the plan is not here or holds nothing.
fn placeholder(draft: &TodoDraft) -> Div {
    let text = match &draft.plan {
        None => "Reading the commits\u{2026}",
        Some(Err(_)) => "Nothing to replay.",
        Some(Ok(_)) => "No commit to replay.",
    };
    div()
        .flex_none()
        .px_2()
        .py(px(3.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme::text_faint())
        .child(text.to_string())
}

/// One step: the verb chip, the short id, the subject — the one written for
/// a reword or a squash — and whether the commit is published and what points
/// at it. A click selects, a drag lands before or after another row, and the
/// row dragged is dimmed with the landing line drawn where it would go.
fn step_row(
    draft: &TodoDraft,
    index: usize,
    subject: &str,
    state: RowState,
    box_bounds: &Rc<Cell<Option<Bounds<Pixels>>>>,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let step = &draft.steps[index];
    let dropped = step.verb == TodoVerb::Drop;
    let commit = draft.commit(index);
    let dragged = state.drag.is_some_and(|(from, _)| from == index);
    let (above, below) = match state.drag {
        Some((from, to)) if !lands_in_place(from, to) => (
            to == index,
            to == draft.steps.len() && index + 1 == draft.steps.len(),
        ),
        _ => (false, false),
    };
    let refs: &[String] = commit.map(|commit| commit.refs.as_slice()).unwrap_or(&[]);
    // The listener outlives this frame, so it keeps its own handle to the box's bounds.
    let box_bounds = Rc::clone(box_bounds);
    div()
        .id(("ref-todo-step", index))
        .relative()
        .flex_none()
        .h(px(ROW_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .px_1()
        .rounded(px(4.0))
        .border_1()
        // Every row has a border so the rows line up; it takes the row's own
        // color, except for the focused anchor, which wears the ring.
        .border_color(if state.anchor && state.ring {
            theme::accent()
        } else if state.chosen {
            theme::selection()
        } else {
            theme::chip()
        })
        .map(|this| {
            if state.chosen {
                this.bg(theme::selection())
            } else {
                this.hover(|style| style.bg(theme::hover()))
            }
        })
        .when(dragged, |this| this.opacity(0.55))
        .on_click(
            cx.listener(move |view: &mut Workspace, event: &ClickEvent, _, cx| {
                let shift = matches!(event, ClickEvent::Mouse(click) if click.down.modifiers.shift);
                view.todo_select(Some(index), shift, cx);
            }),
        )
        .on_drag(StepDrag(index), |_, _, _, cx| cx.new(|_| gpui::Empty))
        .on_drag_move(cx.listener(
            move |view: &mut Workspace, event: &DragMoveEvent<StepDrag>, _, cx| {
                let position = event.event.position;
                // Only a pointer over the row, inside the box's bounds, lands
                // here: a row scrolled under the box's edge is not on screen.
                if !event.bounds.contains(&position)
                    || !box_bounds
                        .get()
                        .is_some_and(|bounds| bounds.contains(&position))
                {
                    return;
                }
                let from = event.drag(cx).0;
                let to = drop_target(index, &event.bounds, position.y);
                view.set_todo_drag(Some((from, to)), cx);
            },
        ))
        .child(verb_chip(step.verb))
        .child(oid_cell(
            commit.map(|commit| commit.short.as_str()).unwrap_or(""),
            dropped,
        ))
        .child(subject_cell(subject, dropped))
        .children(
            commit
                .is_some_and(|commit| commit.published && !dropped)
                .then(|| theme::badge("published", theme::warning(), rgb(0xf6eedb).into())),
        )
        .children(
            refs.iter()
                .take(MAX_REF_BADGES)
                .cloned()
                .map(|label| theme::badge(label, theme::text_muted(), theme::surface())),
        )
        .children(
            (refs.len() > MAX_REF_BADGES)
                .then(|| theme::hint(format!("+{}", refs.len() - MAX_REF_BADGES)).flex_none()),
        )
        .when(above, |this| this.child(landing_line(-1.5)))
        .when(below, |this| this.child(landing_line(ROW_HEIGHT - 0.5)))
}

/// The line under the pointer's side of a row: where a dragged step lands.
fn landing_line(top: f32) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(top))
        .h(px(2.0))
        .rounded(px(1.0))
        .bg(theme::accent())
}

/// The verb as a chip, colored by what it does to the commit.
fn verb_chip(verb: TodoVerb) -> Div {
    let (color, background) = verb_colors(verb);
    div()
        .flex_none()
        .w(px(VERB_WIDTH))
        .child(theme::badge(verb.label(), color, background))
}

/// A pick is quiet; an edit warns that the rebase stops there; a reword and
/// the folds say the commit changes; a drop is struck in the danger color.
fn verb_colors(verb: TodoVerb) -> (Hsla, Hsla) {
    match verb {
        TodoVerb::Pick => (theme::text_muted(), theme::surface()),
        TodoVerb::Edit => (theme::warning(), rgb(0xf6eedb).into()),
        TodoVerb::Reword => (theme::accent(), theme::accent_soft()),
        TodoVerb::Squash | TodoVerb::Fixup => (theme::success(), rgb(0xe4f0e8).into()),
        TodoVerb::Drop => (theme::danger(), theme::danger_soft()),
    }
}

/// The abbreviated id; a dropped step's is struck and dimmed, and the row
/// stays in place as the placeholder of what is gone.
fn oid_cell(short: &str, dropped: bool) -> Div {
    div()
        .flex_none()
        .w(px(OID_WIDTH))
        .pr_1()
        .truncate()
        .font_family(MONO)
        .text_size(px(11.0))
        .map(|this| {
            if dropped {
                this.line_through().text_color(theme::text_faint())
            } else {
                this.text_color(theme::text_muted())
            }
        })
        .child(short.to_string())
}

/// The subject on one line, cut with an ellipsis; the written one is shown
/// for a reword or a squash.
fn subject_cell(subject: &str, dropped: bool) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .pr_1()
        .truncate()
        .text_size(px(11.5))
        .line_height(px(15.0))
        .map(|this| {
            if dropped {
                this.line_through().text_color(theme::text_faint())
            } else {
                this.text_color(theme::text())
            }
        })
        .child(subject.to_string())
}

/// The verb buttons for the selection, then the arrows that move it up or
/// down a place; with nothing selected the buttons are muted.
fn verb_buttons(draft: &TodoDraft, cx: &Context<Workspace>) -> Div {
    let rows = draft.selected_rows();
    let enabled = !rows.is_empty();
    let current = rows
        .first()
        .and_then(|&index| draft.steps.get(index))
        .map(|step| step.verb);
    div()
        .flex_none()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap_1()
        .children(VERBS.iter().map(|(id, verb)| {
            let chosen = enabled && current == Some(*verb);
            choice_button(
                id,
                verb.label(),
                chosen,
                enabled,
                cx.listener(move |view: &mut Workspace, _, _, cx| view.todo_set_verb(*verb, cx)),
            )
        }))
        .child(div().flex_1().min_w(px(0.0)))
        .child(choice_button(
            "ref-todo-up",
            "\u{2191}",
            false,
            enabled,
            cx.listener(|view: &mut Workspace, _, _, cx| view.todo_move_selection_by(-1, cx)),
        ))
        .child(choice_button(
            "ref-todo-down",
            "\u{2193}",
            false,
            enabled,
            cx.listener(|view: &mut Workspace, _, _, cx| view.todo_move_selection_by(1, cx)),
        ))
}

/// A small button: filled while the selection has that verb, outlined when
/// it has another, muted with nothing selected — and a muted button takes no
/// click, since there is nothing it would act on.
fn choice_button(
    id: &'static str,
    label: &'static str,
    chosen: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(22.0))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .border_1()
        .text_size(px(10.5))
        .line_height(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .map(|this| match (enabled, chosen) {
            (false, _) => this
                .bg(theme::chip())
                .border_color(theme::chip())
                .text_color(theme::text_faint()),
            (true, true) => this
                .bg(theme::accent())
                .border_color(theme::accent())
                .text_color(rgb(0xffffff)),
            (true, false) => this
                .bg(theme::surface())
                .border_color(theme::border())
                .text_color(theme::text()),
        })
        .when(enabled, |this| {
            this.cursor_pointer()
                .hover(move |style| {
                    style.bg(if chosen {
                        rgb(0x2a5fc2).into()
                    } else {
                        theme::hover()
                    })
                })
                .on_click(on_click)
        })
        .child(label)
}

/// The subject editor of step `index`: the single-line field, and Save for
/// taking the subject as it stands. Enter and Esc are the field's own keys.
/// The move keys are kept from the history behind the dialog, since the step
/// being edited is a place in the list that a move would change under it.
fn subject_editor(
    draft: &TodoDraft,
    index: usize,
    view: &Workspace,
    window: &Window,
    cx: &Context<Workspace>,
) -> Div {
    let short = draft
        .commit(index)
        .map(|commit| commit.short.as_str())
        .unwrap_or("");
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(note(format!(
            "Subject of step {} ({short}): Enter saves, Esc keeps the previous subject.",
            index + 1
        )))
        .on_action(cx.listener(|_: &mut Workspace, _: &GoToParent, _, cx| cx.stop_propagation()))
        .on_action(cx.listener(|_: &mut Workspace, _: &HunkNext, _, cx| cx.stop_propagation()))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w(px(0.0)).child(field(
                    view,
                    window,
                    cx,
                    RefField::Message,
                    &draft.message,
                    "Subject",
                )))
                .child(action_button(
                    "ref-todo-save",
                    "Save".to_string(),
                    true,
                    false,
                    cx.listener(|view: &mut Workspace, _, window, cx| {
                        view.todo_finish_subject(window, cx)
                    }),
                )),
        )
}

/// The step that wants a subject: the sentence saying which, and the button
/// that opens its editor; nothing while the Rebase button is not waiting on
/// one.
fn wanted_subject(draft: &TodoDraft, cx: &Context<Workspace>) -> Option<Div> {
    let index = match draft.blocked() {
        Some(TodoBlock::Message(index)) => index,
        _ => return None,
    };
    Some(
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(problem_text(&wants_subject_text(draft, index)))
            .child(action_button(
                "ref-todo-edit-subject",
                "Edit subject".to_string(),
                true,
                false,
                cx.listener(move |view: &mut Workspace, _, window, cx| {
                    view.todo_edit_subject(index, window, cx);
                }),
            )),
    )
}

/// A sentence in the danger color, taking the width it is given.
fn problem_text(text: &str) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .text_size(px(11.5))
        .line_height(px(16.0))
        .text_color(theme::danger())
        .child(text.to_string())
}

/// Why Git would not take the todo as it stands, on its own line.
fn problem_line(text: String) -> Div {
    div()
        .flex_none()
        .px(px(16.0))
        .py(px(2.0))
        .child(problem_text(&text))
}

/// The switches: whether the branches pointing at these commits move with
/// them — greyed with the reason when there are none —, autostash, and the
/// backup of the commits before, with its name while it is on.
fn switches(draft: &TodoDraft, view: &Workspace, window: &Window, cx: &Context<Workspace>) -> Div {
    let dependents = draft.dependents();
    let backup_reason = if draft.plan().is_none() {
        "The commits are still being read."
    } else {
        "The branch has no commit yet, so there is no committed history to back up."
    };
    let can_backup = draft.plan().is_some_and(|plan| !plan.tip.0.is_empty());
    let mut body = div().flex_none().flex().flex_col().gap(px(2.0));
    body = body.child(if dependents.is_empty() {
        greyed_check_row(
            "ref-todo-update-refs",
            "Update refs",
            &update_refs_detail(dependents),
        )
    } else {
        check_row(
            "ref-todo-update-refs",
            draft.update_refs,
            "Update refs",
            &update_refs_detail(dependents),
            cx.listener(|view: &mut Workspace, _, _, cx| {
                view.todo_toggle(TodoOption::UpdateRefs, cx)
            }),
        )
    });
    body = body.child(check_row(
        "ref-todo-autostash",
        draft.autostash,
        "Autostash",
        "Local changes are stashed before the rebase and put back after; a \
         conflict leaves them in the stash.",
        cx.listener(|view: &mut Workspace, _, _, cx| view.todo_toggle(TodoOption::Autostash, cx)),
    ));
    body = body.child(if can_backup {
        check_row(
            "ref-todo-backup",
            draft.backup,
            "Back up the commits before",
            "A branch at the commit the branch moves from. It holds committed history only, \
             never the working tree or the index.",
            cx.listener(|view: &mut Workspace, _, _, cx| view.todo_toggle(TodoOption::Backup, cx)),
        )
    } else {
        greyed_check_row(
            "ref-todo-backup",
            "Back up the commits before",
            backup_reason,
        )
    });
    if draft.backup && can_backup {
        body = body.child(field(
            view,
            window,
            cx,
            RefField::Name,
            &draft.backup_name,
            "Backup branch name, e.g. backup/main-1",
        ));
    }
    body
}

/// The commit of the selected step: its id, whether it is published and what
/// points at it, over its message. The diff is not shown: it takes a reading
/// of its own, which the Review Window does for the commit it opens.
fn preview(draft: &TodoDraft) -> Stateful<Div> {
    let commit = draft.selected.and_then(|index| draft.commit(index));
    let mut body = div()
        .id("ref-todo-preview")
        .flex_none()
        .max_h(px(PREVIEW_HEIGHT))
        .overflow_y_scroll()
        .p(px(8.0))
        .rounded(px(6.0))
        .bg(theme::chip())
        .flex()
        .flex_col()
        .gap(px(2.0));
    let Some(commit) = commit else {
        let text = if draft.plan().is_none() {
            "Reading the commits\u{2026}"
        } else {
            "Select a step to read its commit."
        };
        return body.child(hint_line(text));
    };
    body = body.child(
        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(theme::caption("COMMIT"))
            .child(
                div()
                    .flex_none()
                    .font_family(MONO)
                    .text_size(px(10.5))
                    .text_color(theme::text_muted())
                    .child(commit.short.clone()),
            )
            .children(
                commit
                    .published
                    .then(|| theme::badge("published", theme::warning(), rgb(0xf6eedb).into())),
            )
            .children(
                commit
                    .refs
                    .iter()
                    .take(MAX_REF_BADGES)
                    .cloned()
                    .map(|label| theme::badge(label, theme::text_muted(), theme::surface())),
            ),
    );
    body.child(details::message_section(&commit_message(commit)))
}

/// A line of the preview when there is nothing to show.
fn hint_line(text: &str) -> Div {
    div()
        .flex_none()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(theme::text_muted())
        .child(text.to_string())
}

/// The hint of what the order does, and the way to the review page.
fn review_row(draft: &TodoDraft, cx: &Context<Workspace>) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(theme::hint(review_hint(draft)).flex_1().min_w(px(0.0)))
        .child(action_button(
            "ref-todo-review",
            "Review\u{2026}".to_string(),
            draft.plan().is_some(),
            false,
            cx.listener(|view: &mut Workspace, _, _, cx| view.todo_set_review(true, cx)),
        ))
}

/// The review page: what the rebase will do, the commits as they will be
/// replayed, the branches that move and where the commits before are kept,
/// and the way back to the list.
fn review_body(draft: &TodoDraft, cx: &Context<Workspace>) -> Div {
    let dependents: &[String] = if draft.update_refs {
        draft.dependents()
    } else {
        &[]
    };
    let mut body = div()
        .id("ref-todo-review-body")
        .flex_auto()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .px(px(16.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(note("What the rebase will do"))
        .child(lines_box("ref-todo-review-lines", draft.review_lines()))
        .child(note("The commits as they are replayed, oldest first"))
        .child(lines_box("ref-todo-rewrite", rewrite_lines(draft)));
    if !dependents.is_empty() {
        body = body
            .child(note("Branches that move with them"))
            .child(lines_box("ref-todo-review-refs", dependents.to_vec()));
    }
    if draft.backup {
        body = body.child(note(format!(
            "The commits before are kept on {} (committed history only).",
            draft.backup_name.text()
        )));
    }
    div().flex_auto().min_h(px(0.0)).flex().flex_col().child(
        body.child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .child(action_button(
                    "ref-todo-back",
                    "Back".to_string(),
                    true,
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.todo_set_review(false, cx)),
                )),
        ),
    )
}

/// A box of lines, cut at the list's height and scrolled beyond, as the
/// merge dialog's prediction.
fn lines_box(id: &'static str, lines: Vec<String>) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .max_h(px(LIST_HEIGHT))
        .overflow_y_scroll()
        .p(px(8.0))
        .rounded(px(6.0))
        .bg(theme::chip())
        .flex()
        .flex_col()
        .gap(px(2.0))
        .children(lines.into_iter().map(|line| {
            div()
                .flex_none()
                .text_size(px(11.5))
                .line_height(px(16.0))
                .text_color(theme::text_muted())
                .child(line)
        }))
}

#[cfg(test)]
mod tests {
    use gpui::{point, size};
    use pitui_core::CommitHash;
    use pitui_git::desktop::todo_ops::{Base, PlanRequest};

    use super::*;
    use crate::todo_dialogs::TodoPreset;

    fn oid(char: char) -> CommitHash {
        CommitHash(char.to_string().repeat(40))
    }

    fn commit(char: char, subject: &str, published: bool) -> TodoCommit {
        TodoCommit {
            oid: oid(char),
            short: char.to_string().repeat(8),
            subject: subject.to_string(),
            body: String::new(),
            published,
            refs: Vec::new(),
        }
    }

    fn draft(commits: Vec<TodoCommit>) -> TodoDraft {
        let mut draft = TodoDraft::new(
            PlanRequest {
                branch: Some("main".to_string()),
                base: Base::Upstream,
            },
            Some("main".to_string()),
            TodoPreset::None,
            &["main".to_string()],
            0,
        );
        let plan = TodoPlan {
            branch: Some("main".to_string()),
            base: Some(oid('0')),
            onto: Some(oid('0')),
            onto_name: "origin/main".to_string(),
            tip: commits
                .last()
                .map(|commit| commit.oid.clone())
                .unwrap_or(oid('0')),
            commits,
            dependents: vec!["topic".to_string()],
        };
        assert!(draft.set_plan(Ok(plan)));
        draft
    }

    #[test]
    fn the_base_is_named_and_said_not_to_be_listed() {
        let draft = draft(vec![commit('a', "Add a", false)]);
        let plan = draft.plan().expect("the plan");
        assert_eq!(
            base_line(plan),
            "Replaying onto origin/main from 00000000 \u{2014} the base itself is not in the list."
        );
        let mut root = plan.clone();
        root.base = None;
        root.onto_name = String::new();
        assert_eq!(
            base_line(&root),
            "From the root commit: every commit of the branch is listed."
        );
        root.onto_name = "main".to_string();
        assert_eq!(
            base_line(&root),
            "From the root commit: every commit of the branch is listed, onto main."
        );
    }

    #[test]
    fn the_step_without_a_subject_is_named() {
        let mut draft = draft(vec![
            commit('a', "Add a", false),
            commit('b', "Add b", false),
        ]);
        draft.steps[1].verb = TodoVerb::Reword;
        assert_eq!(draft.blocked(), Some(TodoBlock::Message(1)));
        assert_eq!(
            wants_subject_text(&draft, 1),
            "Step 2 (bbbbbbbb) is a reword and has no subject yet."
        );
        assert!(waiting_lines(&draft).is_empty(), "said with its button");
        draft.subjects[1] = Some("Add b, reworded".to_string());
        assert_eq!(draft.blocked(), None);
        draft.steps[0].verb = TodoVerb::Fixup;
        assert_eq!(
            waiting_lines(&draft),
            vec![
                "Step 1 folds its commit into the one before it, and no kept commit comes before \
                 it"
                .to_string()
            ]
        );
    }

    #[test]
    fn a_failed_plan_is_its_own_sentence() {
        let mut draft = TodoDraft::new(
            PlanRequest {
                branch: None,
                base: Base::Root,
            },
            None,
            TodoPreset::None,
            &[],
            0,
        );
        assert!(draft.set_plan(Err("No upstream\nNothing to replay".to_string())));
        assert_eq!(
            waiting_lines(&draft),
            vec!["Git could not list the commits: No upstream".to_string()]
        );
        assert_eq!(
            review_hint(&draft),
            "The review sums up what the rebase will do."
        );
    }

    #[test]
    fn the_review_lists_the_kept_steps_with_their_written_subjects() {
        let mut draft = draft(vec![
            commit('a', "Add a", false),
            commit('b', "Add b", true),
            commit('c', "Add c", false),
        ]);
        draft.steps[1].verb = TodoVerb::Drop;
        draft.steps[2].verb = TodoVerb::Squash;
        draft.subjects[2] = Some("Add a and c".to_string());
        assert_eq!(
            rewrite_lines(&draft),
            vec![
                "Pick aaaaaaaa Add a".to_string(),
                "Squash cccccccc Add a and c".to_string(),
            ]
        );
        assert_eq!(review_hint(&draft), "3 commits become 1");
    }

    #[test]
    fn the_switch_names_the_branches_or_says_there_are_none() {
        assert_eq!(
            update_refs_detail(&["topic".to_string(), "wip".to_string()]),
            "Also moves topic, wip."
        );
        assert_eq!(
            update_refs_detail(&[]),
            "No other branch points at these commits, so there is nothing to move."
        );
    }

    #[test]
    fn the_message_is_the_subject_over_the_body() {
        let mut commit = commit('a', "Add a", false);
        assert_eq!(commit_message(&commit), "Add a");
        commit.body = "Why the lexer is added.\n".to_string();
        assert_eq!(commit_message(&commit), "Add a\n\nWhy the lexer is added.");
    }

    #[test]
    fn a_drop_lands_before_or_after_the_row_under_the_pointer() {
        let bounds = Bounds {
            origin: point(px(0.0), px(100.0)),
            size: size(px(400.0), px(ROW_HEIGHT)),
        };
        assert_eq!(drop_target(2, &bounds, px(100.0)), 2);
        assert_eq!(drop_target(2, &bounds, px(110.0)), 2);
        assert_eq!(drop_target(2, &bounds, px(111.0)), 3);
        assert_eq!(drop_target(2, &bounds, px(121.0)), 3);
    }

    #[test]
    fn a_drop_on_itself_lands_in_place() {
        assert!(lands_in_place(2, 2), "its upper half: before itself");
        assert!(lands_in_place(2, 3), "its lower half: after itself");
        assert!(!lands_in_place(2, 0));
        assert!(!lands_in_place(0, 3));
        assert!(!lands_in_place(2, 1));
    }

    #[test]
    fn the_verbs_are_six_with_ids_of_their_own() {
        let verbs: Vec<TodoVerb> = VERBS.iter().map(|(_, verb)| *verb).collect();
        assert_eq!(
            verbs,
            [
                TodoVerb::Pick,
                TodoVerb::Edit,
                TodoVerb::Reword,
                TodoVerb::Squash,
                TodoVerb::Fixup,
                TodoVerb::Drop
            ]
        );
        let ids: Vec<&str> = VERBS.iter().map(|(id, _)| *id).collect();
        assert!(ids.iter().all(|id| id.starts_with("ref-todo-")));
    }
}
