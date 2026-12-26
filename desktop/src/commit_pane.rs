//! The commit pane under the patch of the Local Changes pane: what Git refused
//! or a hook printed, the row that says what a commit would do, the message
//! editor and the Recent menu over it.
//!
//! The editing rules live in [`crate::commit_editor::Editor`] and every action
//! in the state layer; this module draws them and owns only what is pure
//! layout — which lines are on screen, how a line splits into spans, and what
//! the status row says. Rendering itself is not unit-tested; the helpers at
//! the bottom are.

use std::{cell::Cell, ops::Range, rc::Rc};

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Div, ElementId, ElementInputHandler, Hsla,
    KeyDownEvent, MouseDownEvent, Pixels, Stateful, Window, canvas, div, prelude::*, px, rgb,
};
use pitui_core::CommitHash;
use pitui_git::desktop::CommitHead;

use crate::changes;
use crate::commit_editor::{Editor, SUBJECT_HARD_LIMIT, SUBJECT_SOFT_LIMIT};
use crate::details;
use crate::state::Session;
use crate::theme;
use crate::workspace::Workspace;

/// Lines the editor box is tall for.
const EDITOR_LINES: usize = 5;
/// The status row is as high as the 22px buttons it holds.
const STATUS_HEIGHT: f32 = 22.0;
/// Size and line height of the editor's text.
const TEXT_SIZE: f32 = 13.0;
const LINE_HEIGHT: f32 = 18.0;
/// Padding inside the editor box, and the box's own height: five lines, the
/// padding and the border around them.
const PADDING: f32 = 6.0;
const EDITOR_HEIGHT: f32 = EDITOR_LINES as f32 * LINE_HEIGHT + 2.0 * PADDING + 2.0;
/// Width of the Recent menu, which drops over the editor from the status row,
/// and the height it starts scrolling at.
const MENU_WIDTH: f32 = 260.0;
const MENU_HEIGHT: f32 = 280.0;
/// Lines of a failure or of hook output drawn before the rest is counted.
const MAX_MESSAGE_LINES: usize = 8;
/// Monospace family of a failure or of hook output, the one the patch rows use:
/// Menlo on macOS, Consolas elsewhere.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};

pub(crate) fn render_commit_pane(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> impl IntoElement {
    let failure = session.commit_failure().map(str::to_string);
    let draft_offer = session.commit_draft_offer().is_some();
    let output = session.commit_output().map(str::to_string);
    div()
        .flex_none()
        .flex()
        .flex_col()
        .bg(theme::surface())
        .border_t_1()
        .border_color(theme::border())
        .children(failure.map(|message| failure_block(&message, draft_offer, cx)))
        .children(output.map(|message| output_block(&message, cx)))
        .child(status_row(view, session, cx))
        // The editor carries the `TextInput` context itself; this wrapper adds
        // the one ⌘/Ctrl+Enter and ⌘/Ctrl+⇧Enter are bound to, so they commit
        // only from here and answer no confirmation elsewhere.
        .child(
            div()
                .key_context("CommitEditor")
                .flex_none()
                .child(editor_box(view, session, window, cx)),
        )
}

/// Why the last commit did not happen, in Git's or the hook's own words, with
/// the ways out: take the message a hook proposed, or dismiss the block.
fn failure_block(message: &str, offer: bool, cx: &Context<Workspace>) -> Div {
    let clipped = clip_lines(message, MAX_MESSAGE_LINES);
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1p5()
        .bg(theme::danger_soft())
        .border_b_1()
        .border_color(rgb(0xecd9d6))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(theme::caption("COULD NOT COMMIT").text_color(theme::danger()))
                .child(div().flex_1().min_w(px(0.0)))
                .children(offer.then(|| {
                    theme::button(
                        "commit-use-draft",
                        "Use hook's message",
                        false,
                        cx.listener(|view: &mut Workspace, _, _, cx| view.accept_commit_draft(cx)),
                    )
                }))
                .child(theme::button(
                    "commit-failure-dismiss",
                    "Dismiss",
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.dismiss_commit_failure(cx)),
                )),
        )
        .children(
            clipped
                .lines
                .iter()
                .map(|line| message_line(line, theme::danger())),
        )
        .children((clipped.more > 0).then(|| {
            message_line(
                &format!("+{} more lines", clipped.more),
                theme::text_faint(),
            )
        }))
}

/// What a hook printed. Git did not refuse anything, so the block only informs
/// and goes away with one button.
fn output_block(message: &str, cx: &Context<Workspace>) -> Div {
    let clipped = clip_lines(message, MAX_MESSAGE_LINES);
    div()
        .flex_none()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1p5()
        .bg(theme::hover())
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(theme::caption("HOOK OUTPUT"))
                .child(div().flex_1().min_w(px(0.0)))
                .child(theme::button(
                    "commit-output-dismiss",
                    "Dismiss",
                    false,
                    cx.listener(|view: &mut Workspace, _, _, cx| view.dismiss_commit_output(cx)),
                )),
        )
        .children(
            clipped
                .lines
                .iter()
                .map(|line| message_line(line, theme::text_muted())),
        )
        .children((clipped.more > 0).then(|| {
            message_line(
                &format!("+{} more lines", clipped.more),
                theme::text_faint(),
            )
        }))
}

/// One line of a failure or of hook output: its line breaks kept, anything
/// wider than the pane cut off rather than wrapped.
fn message_line(text: &str, color: Hsla) -> Div {
    div()
        .flex_none()
        .w_full()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .font_family(MONO.to_string())
        .text_color(color)
        .child(text.to_owned())
}

/// The row between the blocks above and the editor: on the left what a commit
/// would do, on the right what the subject measures, the switches that change
/// the commit and the button that starts it. The Recent menu drops out of it.
fn status_row(view: &Workspace, session: &Session, cx: &Context<Workspace>) -> Div {
    let amend = session.amend();
    let staged = session.staged_count();
    let left = status_label(staged, session.amend_target(), amend);
    let published = amend && session.amend_published();
    let subject_len = session.commit_editor().subject_len();
    // An amend needs a commit to rewrite: the switch is offered while there is
    // a `HEAD`, and stays on while the amend runs.
    let show_amend = amend
        || session
            .snapshot()
            .is_some_and(|snapshot| snapshot.head.is_some());
    let signing = session.signing().is_some_and(|signing| signing.enabled);
    // The push after a commit goes to the branch's upstream; the switch is
    // offered only where there is one.
    let push_after = session
        .current_branch_state()
        .is_some_and(|state| state.upstream.is_some());
    let has_recent = !session.recent_messages().is_empty() || !session.recent_authors().is_empty();
    let blocker = session.commit_blocker();
    // A commit waiting for the writes in flight is under way as far as the
    // button is concerned: it runs the moment they land.
    let committing = session.committing() || session.commit_queued();
    // The button already says that a commit is under way.
    let reason = if committing {
        None
    } else {
        blocker.map(|blocker| blocker.label())
    };
    div()
        .flex_none()
        .h(px(STATUS_HEIGHT))
        .w_full()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_2()
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(if amend || staged > 0 {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .child(left),
        )
        .children(published.then(|| {
            theme::hint("\u{26a0} Already pushed to a remote")
                .flex_none()
                .text_color(theme::warning())
        }))
        .child(
            theme::hint(subject_len.to_string())
                .flex_none()
                .text_color(tone_color(subject_tone(subject_len))),
        )
        .children(show_amend.then(|| {
            changes::toggle(
                "commit-amend",
                "Amend",
                amend,
                cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_amend(cx)),
            )
        }))
        .child(changes::toggle(
            "commit-signoff",
            "Sign-off",
            session.signoff(),
            cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_signoff(cx)),
        ))
        .children(push_after.then(|| {
            changes::toggle(
                "commit-push",
                "Push",
                session.push_after(),
                cx.listener(|view: &mut Workspace, _, _, cx| view.toggle_push_after(cx)),
            )
        }))
        .children(signing.then(|| {
            // The padlock is an emoji whatever the font does with it; the word
            // beside it is what carries the muted tone.
            theme::hint("\u{1f512}\u{fe0e} Signed")
                .flex_none()
                .text_color(theme::text_muted())
        }))
        .children(recent_button(view, has_recent, cx))
        .children(reason.map(|reason| {
            div()
                .flex_none()
                .max_w(px(220.0))
                .truncate()
                .text_size(px(11.0))
                .line_height(px(15.0))
                .text_color(theme::danger())
                .child(reason)
        }))
        .child(if committing || blocker.is_some() {
            disabled_commit_button(if committing {
                "Committing\u{2026}"
            } else {
                session.commit_label()
            })
        } else {
            theme::button(
                "commit-submit",
                session.commit_label(),
                true,
                cx.listener(|view: &mut Workspace, _, _, cx| view.commit(cx)),
            )
        })
        // Last, so the menu drops over the editor instead of pushing it down.
        .when(view.commit_menu_open(), |this| {
            this.child(
                recent_menu(session, cx)
                    .absolute()
                    .top(px(STATUS_HEIGHT))
                    .right(px(0.0)),
            )
        })
}

/// `Commit` while it can commit; a grey button with muted text while a commit
/// is under way or something blocks it, which takes no click and points at
/// nothing.
fn disabled_commit_button(label: &'static str) -> Stateful<Div> {
    div()
        .id("commit-submit")
        .flex_none()
        .h(px(26.0))
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .text_size(px(11.5))
        .line_height(px(15.0))
        .bg(theme::chip())
        .text_color(theme::text_muted())
        .child(label)
}

/// `Recent ▾` while the menu is closed and `Recent ▴` while it is, over the
/// room the menu drops into. A canvas fills it, so the menu can tell a press on
/// its own button — which toggles it — from one anywhere else, which closes it.
fn recent_button(view: &Workspace, shown: bool, cx: &Context<Workspace>) -> Option<Div> {
    if !shown {
        return None;
    }
    let bounds = view.recent_button_bounds_cell();
    Some(
        div()
            .flex_none()
            .relative()
            .flex()
            .child(
                canvas(
                    move |painted, _window, _cx| bounds.set(Some(painted)),
                    |_, _, _window, _cx| {},
                )
                .absolute()
                .size_full(),
            )
            .child(details::small_button(
                "commit-recent",
                if view.commit_menu_open() {
                    "Recent \u{25b4}"
                } else {
                    "Recent \u{25be}"
                },
                cx.listener(|view: &mut Workspace, _, window, cx| {
                    view.toggle_commit_menu(window, cx)
                }),
            )),
    )
}

/// The message editor: five lines of the message with the caret between them,
/// the ruler behind column 72 of the subject and the input method's
/// composition marked. Clicking focuses it; the keys it does not claim fall
/// through to the workspace.
fn editor_box(
    view: &Workspace,
    session: &Session,
    window: &Window,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let editor = session.commit_editor();
    let focus = view.commit_focus();
    let focused = focus.is_focused(window);
    let caret_bounds = view.commit_caret_bounds_cell();
    let first = view.commit_first_line_cell();
    let lines = editor.line_count();
    let caret_line = editor.position_of(editor.cursor()).0;
    // The window of lines stays where it was unless the caret left it, and
    // never hangs past the end of a text that shrank under it.
    let shown = visible_lines(caret_line, first.get().min(lines - 1), EDITOR_LINES);
    first.set(shown.start);
    let registration_focus = focus.clone();
    let entity = cx.entity();
    div()
        .id("commit-editor")
        .key_context("TextInput")
        .relative()
        .flex_none()
        .h(px(EDITOR_HEIGHT))
        .mx_2()
        .mb_2()
        .px_2()
        .py(px(PADDING))
        .flex()
        .flex_col()
        .overflow_hidden()
        .rounded(px(4.0))
        .bg(theme::surface())
        .border_1()
        .border_color(if focused {
            theme::accent()
        } else {
            theme::border()
        })
        .cursor_text()
        .track_focus(&focus)
        .on_click(
            cx.listener(|view: &mut Workspace, _, window, cx| view.focus_commit_editor(window, cx)),
        )
        .on_key_down(
            cx.listener(|view: &mut Workspace, event: &KeyDownEvent, window, cx| {
                view.commit_key(&event.keystroke, window, cx)
            }),
        )
        // Painted first, so the text stays above it: it registers this view as
        // the window's input handler for the frame, which is a no-op unless the
        // box has the focus.
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    window.handle_input(
                        &registration_focus,
                        ElementInputHandler::new(bounds, entity),
                        cx,
                    );
                },
            )
            .absolute()
            .size_full(),
        )
        .children(
            shown
                .filter(|line| *line < lines)
                .map(|line| line_row(editor, line, focused, caret_bounds.clone())),
        )
}

/// One line of the editor: its spans left to right, the caret between the two
/// it sits at, and — on the subject line — the ruler behind column 72.
fn line_row(
    editor: &Editor,
    line: usize,
    focused: bool,
    caret_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
) -> Div {
    let range = editor.line_range(line).unwrap_or(0..0);
    let row = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_none()
        .whitespace_nowrap();
    if editor.text().is_empty() {
        return row
            .children(focused.then(|| caret(caret_bounds)))
            .child(placeholder());
    }
    let caret_offset =
        (focused && editor.position_of(editor.cursor()).0 == line).then_some(editor.cursor());
    // A subject that reached the column is split behind it, so the border sits
    // there; a shorter one is padded out to it instead, which keeps the padding
    // clear of the selection and of the composition.
    let split_at_ruler = line == 0 && editor.subject_len() >= SUBJECT_HARD_LIMIT;
    let ruler = split_at_ruler
        .then(|| editor.offset_of(0, SUBJECT_HARD_LIMIT))
        .flatten();
    let mut offset = range.start;
    let mut caret_drawn = false;
    let mut children: Vec<AnyElement> = Vec::new();
    for segment in line_segments(editor, line, ruler) {
        if !caret_drawn && caret_offset == Some(offset) {
            children.push(caret(caret_bounds.clone()).into_any_element());
            caret_drawn = true;
        }
        offset += segment.text.len();
        children.push(
            text_span(&segment)
                .when(split_at_ruler && Some(offset) == ruler, |this| {
                    this.border_r_1().border_color(theme::border())
                })
                .into_any_element(),
        );
    }
    if !caret_drawn && caret_offset == Some(offset) {
        children.push(caret(caret_bounds).into_any_element());
    }
    if line == 0 {
        let padding = ruler_padding(editor.subject_len());
        if !padding.is_empty() {
            children.push(
                text_span(&Segment {
                    text: padding,
                    selected: false,
                    marked: false,
                })
                .border_r_1()
                .border_color(theme::border())
                .into_any_element(),
            );
        }
    }
    row.children(children)
}

/// The spans of line `line`, split behind the ruler offset when that is one of
/// the line's own — its end included, where a subject of exactly 72 leaves it.
fn line_segments(editor: &Editor, line: usize, ruler: Option<usize>) -> Vec<Segment> {
    let range = editor.line_range(line).unwrap_or(0..0);
    let (selection, marked) = (editor.selection(), editor.marked_range());
    match ruler {
        Some(split) if split > range.start && split <= range.end => {
            let mut all = segments(editor.text(), range.start..split, selection, marked.clone());
            all.extend(segments(editor.text(), split..range.end, selection, marked));
            all
        }
        _ => segments(editor.text(), range, selection, marked),
    }
}

/// One span of text, highlighted for the selection or for the composition; the
/// selection wins where a span is both, being the one the user dragged out.
fn text_span(segment: &Segment) -> Div {
    div()
        .text_size(px(TEXT_SIZE))
        .line_height(px(LINE_HEIGHT))
        .text_color(theme::text())
        .when(segment.marked, |this| this.bg(theme::mark()))
        .when(segment.selected, |this| this.bg(theme::selection()))
        .child(segment.text.clone())
}

/// The muted text an empty editor shows in place of a first line.
fn placeholder() -> Div {
    theme::hint("Commit message")
}

/// The 1px caret bar, laid inline between the spans; a canvas inside it records
/// where the platform should put the input method's candidates. The merge
/// editor's result column draws the same caret at the same line height.
pub(crate) fn caret(bounds: Rc<Cell<Option<Bounds<Pixels>>>>) -> Div {
    div()
        .flex_none()
        .relative()
        .w(px(1.0))
        .h(px(LINE_HEIGHT))
        .bg(theme::accent())
        .child(
            canvas(
                move |painted, _window, _cx| bounds.set(Some(painted)),
                |_, _, _window, _cx| {},
            )
            .absolute()
            .size_full(),
        )
}

/// The Recent menu: earlier messages to reuse, then the authors of those
/// commits to credit, over the editor from the status row. A press anywhere
/// outside closes it, save for the button that opened it.
fn recent_menu(session: &Session, cx: &Context<Workspace>) -> Stateful<Div> {
    let mut children: Vec<AnyElement> = Vec::new();
    let mut divided = false;
    for (index, row) in recent_rows(session.recent_messages(), session.recent_authors())
        .into_iter()
        .enumerate()
    {
        let kind = row.kind.clone();
        if matches!(kind, Pick::Author(_)) && !divided {
            divided = true;
            if !children.is_empty() {
                // The messages are what was said, the authors whom to credit.
                children.push(divider().into_any_element());
            }
        }
        children.push(match kind {
            Pick::Message(message) => recent_row(
                ("commit-recent-message", index),
                row,
                cx.listener(move |view: &mut Workspace, _, _, cx| {
                    view.use_recent_message(message, cx)
                }),
            )
            .into_any_element(),
            Pick::Author(author) => recent_row(
                ("commit-recent-author", index),
                row,
                cx.listener(move |view: &mut Workspace, _, _, cx| {
                    view.insert_co_author(&author, cx)
                }),
            )
            .into_any_element(),
        });
    }
    div()
        .id("commit-recent-menu")
        .flex()
        .flex_col()
        .w(px(MENU_WIDTH))
        .max_h(px(MENU_HEIGHT))
        .overflow_y_scroll()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .rounded(px(6.0))
        .shadow_md()
        .p_1()
        .gap_0p5()
        .on_mouse_down_out(cx.listener(
            |view: &mut Workspace, event: &MouseDownEvent, window, cx| {
                let inside = view
                    .recent_button_bounds()
                    .is_some_and(|bounds| bounds.contains(&event.position));
                if !inside {
                    view.close_commit_menu(window, cx);
                }
            },
        ))
        .children(children)
}

/// One row of the Recent menu: what it says, and the muted line under a
/// message that has a body.
fn recent_row(
    id: impl Into<ElementId>,
    row: RecentRow,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .px_2()
        .py_1()
        .flex()
        .flex_col()
        .gap_0p5()
        .flex_none()
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme::hover()))
        .on_click(on_click)
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(px(11.5))
                .line_height(px(15.0))
                .text_color(theme::text())
                .child(row.label),
        )
        .children(row.detail.map(|detail| {
            div()
                .w_full()
                .truncate()
                .text_size(px(10.5))
                .line_height(px(13.0))
                .text_color(theme::text_faint())
                .child(detail)
        }))
}

/// The line between the messages and the authors of the Recent menu.
fn divider() -> Div {
    div()
        .flex_none()
        .h(px(1.0))
        .w_full()
        .my(px(2.0))
        .bg(theme::border())
}

/// One span of a line: a run of text that is selected, marked, both or neither.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Segment {
    pub(crate) text: String,
    pub(crate) selected: bool,
    pub(crate) marked: bool,
}

/// `range` of `text` — one line of the editor, without its line break — split
/// at every edge of the selection and of the marked range that falls inside it.
/// Empty pieces are left out, so the spans of a line concatenate to the line.
pub(crate) fn segments(
    text: &str,
    range: Range<usize>,
    selection: Option<(usize, usize)>,
    marked: Option<Range<usize>>,
) -> Vec<Segment> {
    let mut cuts = vec![range.start, range.end];
    if let Some((start, end)) = selection {
        cuts.extend([start, end]);
    }
    if let Some(marked) = marked.as_ref() {
        cuts.extend([marked.start, marked.end]);
    }
    // An offset outside the line, or inside a character, is no edge: the text
    // around it stays one span.
    cuts.retain(|cut| *cut >= range.start && *cut <= range.end && text.is_char_boundary(*cut));
    cuts.sort_unstable();
    cuts.dedup();
    cuts.windows(2)
        .filter(|pair| pair[0] < pair[1])
        .map(|pair| {
            let (start, end) = (pair[0], pair[1]);
            Segment {
                text: text[start..end].to_owned(),
                selected: selection.is_some_and(|(from, to)| from <= start && end <= to),
                marked: marked
                    .as_ref()
                    .is_some_and(|marked| marked.start <= start && end <= marked.end),
            }
        })
        .collect()
}

/// The lines on screen: `count` from `first`, moved up when the caret is above
/// them and down when it is below, else left where it was.
fn visible_lines(caret_line: usize, first: usize, count: usize) -> Range<usize> {
    let first = if caret_line < first {
        caret_line
    } else if caret_line >= first + count {
        caret_line + 1 - count
    } else {
        first
    };
    first..first + count
}

/// How long the subject is: nothing to say, worth a hint, or past the ruler.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Tone {
    Normal,
    Long,
    TooLong,
}

fn subject_tone(len: usize) -> Tone {
    if len > SUBJECT_HARD_LIMIT {
        Tone::TooLong
    } else if len > SUBJECT_SOFT_LIMIT {
        Tone::Long
    } else {
        Tone::Normal
    }
}

fn tone_color(tone: Tone) -> Hsla {
    match tone {
        Tone::Normal => theme::text_muted(),
        Tone::Long => theme::warning(),
        Tone::TooLong => theme::danger(),
    }
}

/// What the left of the status row says: the commit an amend would replace,
/// else how much is staged — counted the way Git counts it, not the way the
/// file column happens to list it.
fn status_label(staged: usize, amend_target: Option<&CommitHead>, amend: bool) -> String {
    // The switch alone names nothing: an unborn branch has no commit to amend.
    if let Some(target) = amend_target.filter(|_| amend) {
        return format!(
            "Amending {} \u{b7} {}",
            short_oid(&target.oid),
            target.subject
        );
    }
    match staged {
        0 => "Nothing staged".to_string(),
        1 => "1 file staged".to_string(),
        staged => format!("{staged} files staged"),
    }
}

/// The first characters of an object id, as many as Git prints by default.
fn short_oid(oid: &CommitHash) -> String {
    oid.0.chars().take(7).collect()
}

/// How far a subject is from the ruler: as many no-break spaces as pad it out
/// to column 72, nothing once it reached the column.
fn ruler_padding(chars: usize) -> String {
    if chars >= SUBJECT_HARD_LIMIT {
        String::new()
    } else {
        "\u{a0}".repeat(SUBJECT_HARD_LIMIT - chars)
    }
}

/// The lines of a message the pane draws, and how many it left out.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Clipped {
    lines: Vec<String>,
    more: usize,
}

/// `text` line by line, its line breaks kept, at most `max` of them: the rest
/// is counted, so a long refusal says how much of it is off screen.
fn clip_lines(text: &str, max: usize) -> Clipped {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max {
        return Clipped {
            lines: lines.iter().map(|line| line.to_string()).collect(),
            more: 0,
        };
    }
    Clipped {
        lines: lines[..max].iter().map(|line| line.to_string()).collect(),
        more: lines.len() - max,
    }
}

/// Which of the Recent menu's two lists a row came from, and what it carries.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Pick {
    Message(usize),
    Author(String),
}

/// One row of the Recent menu.
#[derive(Clone, Debug, Eq, PartialEq)]
struct RecentRow {
    label: String,
    /// The muted second line of a message row: the first line of its body.
    detail: Option<String>,
    kind: Pick,
}

/// The rows of the Recent menu: earlier messages, each with the first line of
/// its body under it, then the authors to credit as co-authors.
fn recent_rows(messages: &[String], authors: &[String]) -> Vec<RecentRow> {
    let mut rows: Vec<RecentRow> = messages
        .iter()
        .enumerate()
        .map(|(index, message)| RecentRow {
            label: message.split('\n').next().unwrap_or("").to_string(),
            detail: body_line(message),
            kind: Pick::Message(index),
        })
        .collect();
    rows.extend(authors.iter().map(|author| RecentRow {
        label: format!("Co-authored-by: {author}"),
        detail: None,
        kind: Pick::Author(author.clone()),
    }));
    rows
}

/// The first line of a message's body: what follows the subject and the blank
/// line Git keeps between the two, `None` for a message without a body.
fn body_line(message: &str) -> Option<String> {
    let body = message.split_once('\n')?.1;
    body.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::{
        Clipped, Pick, RecentRow, Segment, Tone, body_line, clip_lines, line_segments, recent_rows,
        ruler_padding, segments, status_label, subject_tone, visible_lines,
    };
    use crate::commit_editor::{Editor, SUBJECT_HARD_LIMIT, SUBJECT_SOFT_LIMIT};
    use pitui_core::CommitHash;
    use pitui_git::desktop::CommitHead;

    fn segment(text: &str, selected: bool, marked: bool) -> Segment {
        Segment {
            text: text.to_owned(),
            selected,
            marked,
        }
    }

    fn head(oid: &str, subject: &str) -> CommitHead {
        CommitHead {
            oid: CommitHash(oid.to_owned()),
            subject: subject.to_owned(),
            message: subject.to_owned(),
            parents: 1,
        }
    }

    fn row(label: &str, detail: Option<&str>, kind: Pick) -> RecentRow {
        RecentRow {
            label: label.to_owned(),
            detail: detail.map(str::to_string),
            kind,
        }
    }

    // --- segments ---

    #[test]
    fn a_line_without_a_selection_or_a_composition_is_one_span() {
        assert_eq!(
            segments("one two", 0..7, None, None),
            [segment("one two", false, false)]
        );
    }

    #[test]
    fn the_selection_splits_the_line_and_marks_what_it_covers() {
        assert_eq!(
            segments("one two", 0..7, Some((3, 6)), None),
            [
                segment("one", false, false),
                segment(" tw", true, false),
                segment("o", false, false),
            ]
        );
    }

    #[test]
    fn a_selection_running_over_the_line_break_marks_only_this_line() {
        let text = "one two";
        assert_eq!(
            segments(text, 4..7, Some((2, 9)), None),
            [segment("two", true, false)]
        );
        assert_eq!(
            segments(text, 0..3, Some((4, 7)), None),
            [segment("one", false, false)]
        );
    }

    #[test]
    fn the_marked_range_splits_the_line_like_the_selection() {
        assert_eq!(
            segments("one two", 0..7, None, Some(0..3)),
            [segment("one", false, true), segment(" two", false, false)]
        );
    }

    #[test]
    fn a_span_can_be_both_selected_and_marked() {
        // Selected "one tw", marked from the "e": the edges of both cut.
        assert_eq!(
            segments("one two", 0..7, Some((0, 6)), Some(2..7)),
            [
                segment("on", true, false),
                segment("e tw", true, true),
                segment("o", false, true),
            ]
        );
    }

    #[test]
    fn edges_inside_a_character_are_no_edges() {
        // An edge reported inside the emoji (byte 3 of `a🎉b`) is dropped: the
        // character stays in one span, which the selection to there does not
        // cover.
        assert_eq!(
            segments("a\u{1f389}b", 0..6, Some((0, 3)), None),
            [segment("a\u{1f389}b", false, false)]
        );
        // A selection past the character covers it whole.
        assert_eq!(
            segments("a\u{1f389}b", 0..6, Some((0, 5)), None),
            [
                segment("a\u{1f389}", true, false),
                segment("b", false, false)
            ]
        );
    }

    #[test]
    fn an_empty_line_has_no_spans() {
        assert_eq!(segments("one\n\nthree", 4..4, Some((0, 9)), None), []);
    }

    #[test]
    fn the_spans_of_a_line_concatenate_to_the_line() {
        // `a🎉c\n` is seven bytes, so the second line is 7..18.
        let text = "a\u{1f389}c\nsecond line";
        let all = segments(text, 7..18, Some((0, 14)), Some(9..16));
        let joined: String = all.iter().map(|span| span.text.clone()).collect();
        assert_eq!(joined, "second line");
        assert_eq!(
            all,
            [
                segment("se", true, false),
                segment("cond ", true, true),
                segment("li", false, true),
                segment("ne", false, false),
            ]
        );
    }

    // --- line_segments ---

    #[test]
    fn a_subject_of_exactly_72_is_one_span_up_to_the_ruler() {
        let subject = "a".repeat(SUBJECT_HARD_LIMIT);
        let editor = Editor::new(&subject);
        // The ruler is the end of the line there, which is no split at all.
        let ruler = editor.offset_of(0, SUBJECT_HARD_LIMIT);
        assert_eq!(ruler, editor.line_range(0).map(|range| range.end));
        assert_eq!(
            line_segments(&editor, 0, ruler),
            [segment(&subject, false, false)]
        );
    }

    #[test]
    fn a_subject_past_72_is_split_at_the_ruler() {
        let editor = Editor::new(&format!("{}zz", "a".repeat(SUBJECT_HARD_LIMIT)));
        let ruler = editor.offset_of(0, SUBJECT_HARD_LIMIT);
        assert_eq!(
            line_segments(&editor, 0, ruler),
            [
                segment(&"a".repeat(SUBJECT_HARD_LIMIT), false, false),
                segment("zz", false, false),
            ]
        );
        // The body lines are never split: their caller passes no ruler.
        let editor = Editor::new(&format!("subject\n{}", "b".repeat(80)));
        assert_eq!(line_segments(&editor, 1, None).len(), 1);
    }

    // --- visible_lines ---

    #[test]
    fn a_caret_inside_the_window_leaves_it_alone() {
        assert_eq!(visible_lines(3, 2, 5), 2..7);
        assert_eq!(visible_lines(2, 2, 5), 2..7);
        assert_eq!(visible_lines(6, 2, 5), 2..7);
    }

    #[test]
    fn a_caret_below_the_window_pulls_it_down() {
        assert_eq!(visible_lines(7, 2, 5), 3..8);
        assert_eq!(visible_lines(40, 0, 5), 36..41);
    }

    #[test]
    fn a_caret_above_the_window_pulls_it_up() {
        assert_eq!(visible_lines(1, 3, 5), 1..6);
        assert_eq!(visible_lines(0, 12, 5), 0..5);
    }

    #[test]
    fn the_window_is_always_count_lines_tall_and_holds_the_caret() {
        for caret in 0..20 {
            let shown = visible_lines(caret, 4, 5);
            assert_eq!(shown.len(), 5);
            assert!(shown.contains(&caret));
        }
    }

    // --- subject_tone ---

    #[test]
    fn the_subject_is_measured_against_the_soft_and_the_hard_limit() {
        assert_eq!(subject_tone(0), Tone::Normal);
        assert_eq!(subject_tone(SUBJECT_SOFT_LIMIT), Tone::Normal);
        assert_eq!(subject_tone(SUBJECT_SOFT_LIMIT + 1), Tone::Long);
        assert_eq!(subject_tone(SUBJECT_HARD_LIMIT), Tone::Long);
        assert_eq!(subject_tone(SUBJECT_HARD_LIMIT + 1), Tone::TooLong);
    }

    // --- status_label ---

    #[test]
    fn an_amend_names_the_commit_it_replaces() {
        let target = head("0123456789abcdef", "Add a ruler");
        assert_eq!(
            status_label(3, Some(&target), true),
            "Amending 0123456 \u{b7} Add a ruler"
        );
        // How much is staged has nothing to do with the amend.
        assert_eq!(
            status_label(0, Some(&target), true),
            "Amending 0123456 \u{b7} Add a ruler"
        );
    }

    #[test]
    fn without_an_amend_the_label_counts_the_staged_files() {
        let target = head("0123456789abcdef", "Add a ruler");
        assert_eq!(status_label(0, None, false), "Nothing staged");
        assert_eq!(status_label(1, None, false), "1 file staged");
        assert_eq!(status_label(4, Some(&target), false), "4 files staged");
    }

    #[test]
    fn an_amend_without_a_target_falls_back_to_the_count() {
        // An unborn branch has nothing to amend, whatever the switch says.
        assert_eq!(status_label(2, None, true), "2 files staged");
    }

    // --- ruler_padding ---

    #[test]
    fn a_short_subject_is_padded_out_to_the_ruler() {
        assert_eq!(ruler_padding(0), "\u{a0}".repeat(SUBJECT_HARD_LIMIT));
        assert_eq!(ruler_padding(71), "\u{a0}");
        assert_eq!(ruler_padding(SUBJECT_HARD_LIMIT), "");
        assert_eq!(ruler_padding(300), "");
    }

    // --- clip_lines ---

    #[test]
    fn a_message_keeps_its_line_breaks() {
        assert_eq!(
            clip_lines("first\nsecond", 8),
            Clipped {
                lines: vec!["first".to_owned(), "second".to_owned()],
                more: 0,
            }
        );
        assert_eq!(clip_lines("", 8).lines, Vec::<String>::new());
        // A Windows line end is one break, not a character of the line.
        assert_eq!(clip_lines("a\r\nb", 8).lines, ["a", "b"]);
    }

    #[test]
    fn a_long_message_is_cut_and_counts_what_is_missing() {
        let message = (0..12)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let clipped = clip_lines(&message, 8);
        assert_eq!(clipped.lines.len(), 8);
        assert_eq!(clipped.lines[7], "line 7");
        assert_eq!(clipped.more, 4);
    }

    // --- recent_rows ---

    #[test]
    fn a_message_row_shows_its_subject_and_the_first_line_of_its_body() {
        assert_eq!(
            recent_rows(
                &["Add a ruler\n\nThe old one drifted.\nMore".to_owned()],
                &[]
            ),
            [row(
                "Add a ruler",
                Some("The old one drifted."),
                Pick::Message(0)
            )]
        );
    }

    #[test]
    fn a_message_without_a_body_has_one_line() {
        assert_eq!(
            recent_rows(&["Only a subject".to_owned()], &[]),
            [row("Only a subject", None, Pick::Message(0))]
        );
        assert_eq!(body_line("subject\n\n   \n"), None);
    }

    #[test]
    fn the_authors_follow_the_messages_as_co_author_lines() {
        let rows = recent_rows(
            &["One".to_owned(), "Two\nbody".to_owned()],
            &["Ada Lovelace <ada@example.com>".to_owned()],
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].detail.as_deref(), Some("body"));
        assert_eq!(
            rows[2],
            row(
                "Co-authored-by: Ada Lovelace <ada@example.com>",
                None,
                Pick::Author("Ada Lovelace <ada@example.com>".to_owned())
            )
        );
    }

    #[test]
    fn nothing_recent_makes_no_rows() {
        assert_eq!(recent_rows(&[], &[]), Vec::<RecentRow>::new());
    }
}
