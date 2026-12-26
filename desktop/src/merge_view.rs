//! The merge editor over the body of the Local Changes pane: one unmerged
//! file as Git wrote it into the working tree, edited in the result column
//! with our side and theirs beside it, conflict by conflict. The state is
//! [`crate::conflict_editor::ConflictEditor`], read from the text alone; this
//! module lays it out — which lines are in which conflict, what the side
//! columns show on each row, what the footer says — and forwards every click
//! and key to the workspace. Rendering itself is not unit-tested; the row
//! classification at the bottom is.
//!
//! The three columns share the result's grid: a line outside every conflict
//! shows the same text on all sides, our side's lines sit on the rows they
//! occupy in the result and theirs on theirs, so a conflict reads down the
//! result with each side beside its own rows, the way the file itself is
//! laid out. The common ancestor, when the left column shows it, is the
//! `|||||||` section Git wrote into the conflict, laid beside our lines and
//! theirs by index.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, ClickEvent, Context, Div, ElementInputHandler, Hsla, KeyDownEvent, Pixels,
    Stateful, Window, canvas, div, prelude::*, px, uniform_list,
};

use pitui_git::desktop::merge_ops::Side;

use crate::commit_pane::{Segment, caret, segments};
use crate::conflict_editor::{ConflictEditor, VersionText};
use crate::keys::{
    MergeNextConflict, MergePrevConflict, MergeSave, MergeTakeBoth, MergeTakeOurs, MergeTakeTheirs,
};
use crate::merge_editor::{self, Choice, Hunk};
use crate::state::{Session, plural};
use crate::theme;
use crate::workspace::Workspace;

/// Height of a row of the result, and the line height its text draws at: the
/// commit editor's, so its caret fits the rows.
const LINE_HEIGHT: f32 = 18.0;
/// Size of the columns' monospace text.
const TEXT_SIZE: f32 = 12.5;
/// The monospace family of the columns.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};
/// The header is as high as the 26px buttons it hold, with room above and
/// below.
const HEADER_HEIGHT: f32 = 34.0;
/// The captions over the columns.
const CAPTION_HEIGHT: f32 = 20.0;
/// The footer's padding above and below its 26px buttons.
const FOOTER_PADDING: f32 = 5.0;
/// The narrowest a side column gets before the row runs past the pane.
const MIN_COLUMN: f32 = 220.0;

/// Where the caret painted, for the input method.
type CaretBounds = Rc<Cell<Option<gpui::Bounds<Pixels>>>>;

/// The editor: the header naming the file and its state, the columns, and the
/// footer with the ways out. The columns carry the `MergeEditor` context, so
/// its bindings — save, the previous or next conflict, the sides — answer only
/// from here, and the `TextInput` context, so the keys the editor knows reach
/// it rather than the workspace.
pub(crate) fn render_merge_editor(
    view: &Workspace,
    session: &Session,
    cx: &Context<Workspace>,
) -> Div {
    let Some(editor) = session.merge_editor() else {
        return div().flex_1();
    };
    let focus = view.merge_focus();
    let registration_focus = focus.clone();
    let entity = cx.entity();
    let scroll = view.merge_scroll_handle();
    let lines = editor.editor.line_count();
    let editable = matches!(editor.read, Some(Ok(())));
    div()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(theme::border())
        .child(header(view, session, editor, cx))
        .child(
            div()
                .key_context("MergeEditor")
                .on_action(cx.listener(|view, _: &MergeSave, _, cx| view.save_merge_resolution(cx)))
                .on_action(cx.listener(|view, _: &MergeNextConflict, _, cx| {
                    view.move_merge_selection(true, cx)
                }))
                .on_action(cx.listener(|view, _: &MergePrevConflict, _, cx| {
                    view.move_merge_selection(false, cx)
                }))
                .on_action(cx.listener(|view, _: &MergeTakeOurs, _, cx| {
                    view.choose_merge_side(Choice::Ours, cx)
                }))
                .on_action(cx.listener(|view, _: &MergeTakeTheirs, _, cx| {
                    view.choose_merge_side(Choice::Theirs, cx)
                }))
                .on_action(cx.listener(|view, _: &MergeTakeBoth, _, cx| {
                    view.choose_merge_side(Choice::Both, cx)
                }))
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .child(captions(view, editor))
                .child(
                    div()
                        .id("merge-editor")
                        .key_context("TextInput")
                        .relative()
                        .flex_1()
                        .min_h(px(0.0))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .when(editable, |this| this.cursor_text())
                        .track_focus(&focus)
                        .on_click(cx.listener(|view: &mut Workspace, _, window, cx| {
                            view.focus_merge_editor(window, cx)
                        }))
                        .on_key_down(cx.listener(
                            |view: &mut Workspace, event: &KeyDownEvent, window, cx| {
                                view.merge_key(&event.keystroke, window, cx)
                            },
                        ))
                        // Painted first, so the text stays above it: it registers
                        // this view as the window's input handler for the frame,
                        // a no-op unless the editor has the focus.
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
                        .child(if editable {
                            div().flex_1().min_h(px(0.0)).relative().child(
                                uniform_list(
                                    "merge-lines",
                                    lines,
                                    cx.processor(move |view, range: Range<usize>, window, cx| {
                                        let Some(editor) = view
                                            .session(cx)
                                            .and_then(|session| session.merge_editor())
                                        else {
                                            return Vec::new();
                                        };
                                        range
                                            .filter(|line| *line < editor.editor.line_count())
                                            .map(|line| line_row(view, editor, line, window, cx))
                                            .collect()
                                    }),
                                )
                                .size_full()
                                .track_scroll(&scroll),
                            )
                        } else {
                            match editor.read.as_ref() {
                                Some(Err(sentence)) => unreadable(session, editor, sentence, cx),
                                _ => div()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(theme::hint("Reading\u{2026}")),
                            }
                        }),
                )
                .child(footer(session, editor, cx)),
        )
}

/// The header: the path, what kind of conflict it is, how many are left, the
/// position among them, the switches of the columns, the external tool and the
/// way out.
fn header(
    view: &Workspace,
    session: &Session,
    editor: &ConflictEditor,
    cx: &Context<Workspace>,
) -> Div {
    let hunks = editor.hunks();
    let resolved = resolved(session, editor);
    let dirty = editor.dirty();
    let path = editor.path().clone();
    let has_base = hunks.iter().any(|hunk| hunk.base.is_some());
    div()
        .flex_none()
        .h(px(HEADER_HEIGHT))
        .w_full()
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .bg(theme::topbar())
        .border_b_1()
        .border_color(theme::border())
        .child(theme::caption("MERGE EDITOR").flex_none())
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.5))
                .line_height(px(16.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::text())
                .truncate()
                .child(path.as_str().to_string()),
        )
        .children(
            editor
                .binary()
                .then(|| theme::badge("BIN", theme::warning(), theme::surface()).flex_none()),
        )
        .child(theme::badge(editor.kind().letters(), theme::danger(), theme::surface()).flex_none())
        .children(
            resolved
                .then(|| theme::badge("Resolved", theme::success(), theme::surface()).flex_none()),
        )
        .child(theme::hint(remaining_text(hunks.len(), resolved)).flex_none())
        .children((!hunks.is_empty() && !resolved).then(|| {
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(theme::tab_button(
                    "merge-conflict-prev",
                    "\u{2039}",
                    cx.listener(|view, _, _, cx| view.move_merge_selection(false, cx)),
                ))
                .child(
                    theme::hint(format!("{} / {}", editor.selected + 1, hunks.len())).flex_none(),
                )
                .child(theme::tab_button(
                    "merge-conflict-next",
                    "\u{203a}",
                    cx.listener(|view, _, _, cx| view.move_merge_selection(true, cx)),
                ))
        }))
        .child(toggle(
            "merge-columns",
            "Three columns",
            editor.three_column,
            !resolved,
            cx.listener(|view, _, _, cx| view.toggle_merge_columns(cx)),
        ))
        .child(toggle(
            "merge-base",
            "Base",
            view.merge_base_shown(),
            editor.three_column && has_base && !resolved,
            cx.listener(|view, _, _, cx| view.toggle_merge_base(cx)),
        ))
        .children(session.mergetool_name().map(|tool| {
            button(
                "merge-mergetool",
                format!("Open in {tool}"),
                !dirty && !resolved,
                cx.listener(move |view: &mut Workspace, _, _, cx| view.run_mergetool(&path, cx)),
            )
            .flex_none()
        }))
        .child(theme::tab_button(
            "merge-close",
            "\u{d7}",
            cx.listener(|view, _, window, cx| view.close_merge_editor(window, cx)),
        ))
}

/// What says how many conflicts are left, or that the path is resolved.
fn remaining_text(hunks: usize, resolved: bool) -> String {
    if resolved {
        return "Staged outside the editor; nothing to save here.".to_string();
    }
    match hunks {
        0 => "No conflict left in the text".to_string(),
        1 => "1 conflict left".to_string(),
        hunks => format!("{hunks} conflicts left"),
    }
}

/// Whether the path the editor shows is still unmerged as the last load
/// listed it: one settled elsewhere — a terminal, the external tool — has
/// nothing left for the editor to save.
fn resolved(session: &Session, editor: &ConflictEditor) -> bool {
    !session
        .conflicts()
        .iter()
        .any(|conflict| conflict.path == *editor.path())
}

/// The captions over the columns: whose version each side shows, as the
/// operation in progress names them.
fn captions(view: &Workspace, editor: &ConflictEditor) -> Div {
    let left = if view.merge_base_shown() {
        "base \u{b7} the common ancestor".to_string()
    } else {
        format!("ours \u{b7} {}", editor.ours_label)
    };
    let mut row = div()
        .flex_none()
        .h(px(CAPTION_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .bg(theme::surface())
        .border_b_1()
        .border_color(theme::border());
    if editor.three_column {
        row = row.child(caption(left));
    }
    row.child(
        theme::caption("result \u{b7} the file, as it will be saved")
            .flex_1()
            .min_w(px(MIN_COLUMN))
            .px_2()
            .truncate(),
    )
    .child(if editor.three_column {
        caption(format!("theirs \u{b7} {}", editor.theirs_label))
    } else {
        div().flex_1().min_w(px(0.0))
    })
}

fn caption(text: String) -> Div {
    div()
        .flex_1()
        .min_w(px(MIN_COLUMN))
        .px_2()
        .truncate()
        .child(theme::caption(text))
}

/// The editor over a file it cannot edit here: the sentence saying why, and
/// what can be done instead — a side, or the external tool.
fn unreadable(
    session: &Session,
    editor: &ConflictEditor,
    sentence: &str,
    cx: &Context<Workspace>,
) -> Div {
    let resolved = resolved(session, editor);
    let ours = editor.path().clone();
    let theirs = editor.path().clone();
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .px_4()
        .child(theme::hint(sentence.to_string()).text_center())
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .children((!resolved).then(|| {
                    button(
                        "merge-binary-ours",
                        format!("Take {}", short_label(&editor.ours_label)),
                        true,
                        cx.listener(move |view: &mut Workspace, _, _, cx| {
                            view.take_side(vec![ours.clone()], Side::Ours, cx)
                        }),
                    )
                }))
                .children((!resolved).then(|| {
                    button(
                        "merge-binary-theirs",
                        format!("Take {}", short_label(&editor.theirs_label)),
                        true,
                        cx.listener(move |view: &mut Workspace, _, _, cx| {
                            view.take_side(vec![theirs.clone()], Side::Theirs, cx)
                        }),
                    )
                }))
                .children(session.mergetool_name().map(|tool| {
                    let path = editor.path().clone();
                    button(
                        "merge-binary-mergetool",
                        format!("Open in {tool}"),
                        !resolved,
                        cx.listener(move |view: &mut Workspace, _, _, cx| {
                            view.run_mergetool(&path, cx)
                        }),
                    )
                })),
        )
}

/// The footer: what is left and what the last save said, then the choices for
/// the selected conflict and for every conflict, the ways out of a file that
/// changed on disk, and the save.
fn footer(session: &Session, editor: &ConflictEditor, cx: &Context<Workspace>) -> Div {
    let resolved = resolved(session, editor);
    let hunks = editor.hunks();
    let editable = editor.editable() && !resolved;
    let (sentence, danger) = footer_sentence(editor, resolved);
    let ours = short_label(&editor.ours_label).to_string();
    let theirs = short_label(&editor.theirs_label).to_string();
    let has_base = editor
        .selected_hunk()
        .is_some_and(|hunk| hunk.base.is_some());
    div()
        .flex_none()
        .min_h(px(26.0 + 2.0 * FOOTER_PADDING))
        .w_full()
        .px_2()
        .py(px(FOOTER_PADDING))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .bg(theme::surface())
        .border_t_1()
        .border_color(theme::border())
        .child(
            theme::hint(sentence)
                .flex_1()
                .min_w(px(0.0))
                .when(danger, |this| this.text_color(theme::danger())),
        )
        .when(editor.changed, |this| {
            this.child(
                button(
                    "merge-reread-disk",
                    "Use the file on disk".to_string(),
                    true,
                    cx.listener(|view, _, _, cx| view.reread_merge_editor(false, cx)),
                )
                .text_color(theme::danger()),
            )
            .child(button(
                "merge-reread-keep",
                "Keep my edit".to_string(),
                true,
                cx.listener(|view, _, _, cx| view.reread_merge_editor(true, cx)),
            ))
        })
        .when(!editor.changed && editable && !hunks.is_empty(), |this| {
            this.child(button(
                "merge-take-ours",
                format!("Take {ours}"),
                true,
                cx.listener(|view, _, _, cx| view.choose_merge_side(Choice::Ours, cx)),
            ))
            .child(button(
                "merge-take-theirs",
                format!("Take {theirs}"),
                true,
                cx.listener(|view, _, _, cx| view.choose_merge_side(Choice::Theirs, cx)),
            ))
            .children(has_base.then(|| {
                button(
                    "merge-take-base",
                    "Take base".to_string(),
                    true,
                    cx.listener(|view, _, _, cx| view.choose_merge_side(Choice::Base, cx)),
                )
            }))
            .child(button(
                "merge-take-both",
                "Keep both".to_string(),
                true,
                cx.listener(|view, _, _, cx| view.choose_merge_side(Choice::Both, cx)),
            ))
            .children((hunks.len() > 1).then(|| {
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(theme::hint("every conflict:").flex_none())
                    .child(theme::tab_button(
                        "merge-all-ours",
                        "\u{2610}",
                        cx.listener(|view, _, _, cx| view.choose_merge_side_all(Choice::Ours, cx)),
                    ))
                    .child(theme::hint(ours.clone()).flex_none())
                    .child(theme::tab_button(
                        "merge-all-theirs",
                        "\u{2610}",
                        cx.listener(|view, _, _, cx| {
                            view.choose_merge_side_all(Choice::Theirs, cx)
                        }),
                    ))
                    .child(theme::hint(theirs.clone()).flex_none())
            }))
        })
        .child(
            crate::ref_dialog::action_button(
                "merge-save",
                "Save & Resolve".to_string(),
                editor.can_save() && !resolved,
                false,
                cx.listener(|view, _, _, cx| view.save_merge_resolution(cx)),
            )
            .flex_none(),
        )
}

/// What the footer says: the refusal, the read, the save, a region that never
/// ends, or what is left.
fn footer_sentence(editor: &ConflictEditor, resolved: bool) -> (String, bool) {
    if let Some(failure) = editor.failure.as_deref() {
        return (failure.to_string(), true);
    }
    if resolved {
        return (
            "The path is staged as resolved; close the editor with \u{d7}.".to_string(),
            false,
        );
    }
    if editor.saving {
        return ("Saving\u{2026}".to_string(), false);
    }
    if editor.read.is_none() {
        return ("Reading the file\u{2026}".to_string(), false);
    }
    if let Some(unclosed) = editor.markers().unclosed {
        return (
            format!(
                "A conflict marker on line {} is never closed; edit the text to close or remove it.",
                unclosed + 1
            ),
            true,
        );
    }
    let hunks = editor.hunks().len();
    match hunks {
        0 if editor.editable() => (
            "Save & Resolve writes the file and stages the path; nothing is committed.".to_string(),
            false,
        ),
        0 => (
            "Nothing to edit here; take a side or use the external tool.".to_string(),
            false,
        ),
        hunks => (
            format!(
                "{hunks} conflict{} left; settle {} before saving.",
                plural(hunks),
                if hunks == 1 { "it" } else { "them all" }
            ),
            false,
        ),
    }
}

/// `HEAD` stays, a branch name is shortened to its last part for a button.
fn short_label(label: &str) -> &str {
    label.rsplit('/').next().unwrap_or(label)
}

/// An outlined button that does nothing while `enabled` is `false`, the way
/// [`crate::ref_dialog::action_button`] does for a filled one.
fn button(
    id: &'static str,
    label: String,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    if enabled {
        theme::button(id, label, false, on_click)
    } else {
        theme::button(id, label, false, |_, _, _| {})
            .text_color(theme::text_faint())
            .cursor_default()
    }
}

/// A header switch that says whether it is on; off while `enabled` is `false`.
fn toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    if enabled {
        crate::changes::toggle(id, label, on, on_click)
    } else {
        crate::changes::toggle(id, label, on, |_, _, _| {})
            .text_color(theme::text_faint())
            .cursor_default()
    }
}

/// Where a line of the result stands: outside every conflict, or which part
/// of one it is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Part {
    /// The `<<<<<<< ` line.
    Start,
    Ours,
    /// The `||||||| ` line.
    BaseStart,
    Base,
    /// The `=======` line.
    Separator,
    Theirs,
    /// The `>>>>>>> ` line.
    End,
}

/// Classifies line `line` of a result with the conflicts `hunks`: `None` when
/// the line is outside every conflict, else the conflict's index and the part
/// the line is.
fn part_of(hunks: &[Hunk], line: usize) -> Option<(usize, Part)> {
    let index = hunks.iter().position(|hunk| hunk.lines.contains(&line))?;
    let hunk = &hunks[index];
    let part = if line == hunk.lines.start {
        Part::Start
    } else if hunk.ours.contains(&line) {
        Part::Ours
    } else if hunk.base.as_ref().is_some_and(|base| base.contains(&line)) {
        Part::Base
    } else if hunk
        .base
        .as_ref()
        .is_some_and(|base| base.start == line + 1)
    {
        Part::BaseStart
    } else if line + 1 == hunk.theirs.start {
        Part::Separator
    } else if hunk.theirs.contains(&line) {
        Part::Theirs
    } else {
        Part::End
    };
    Some((index, part))
}

/// What a side cell shows on a row.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SideText {
    Empty,
    Text(String),
    /// A label or a note, muted: a side's name on its marker row, or why a
    /// side has no version to show.
    Muted(String),
}

/// What the left column shows on `line`: our side's line on one of ours, the
/// ancestor's line beside it when the base is shown, our name on the `<<<<<<<`
/// row and nothing on theirs.
fn left_cell(
    editor: &ConflictEditor,
    hunks: &[Hunk],
    lines: &[&str],
    line: usize,
    base_shown: bool,
) -> SideText {
    let hunk = |index: usize| &hunks[index];
    match part_of(hunks, line) {
        None if !base_shown => SideText::Text(lines.get(line).copied().unwrap_or("").to_string()),
        None => SideText::Empty,
        Some((index, Part::Start)) => SideText::Muted(
            version_note(&editor.ours).unwrap_or_else(|| hunk(index).ours_label.clone()),
        ),
        Some((index, Part::Ours)) => {
            if base_shown {
                kth_base(hunks, lines, index, line - hunk(index).ours.start)
            } else {
                SideText::Text(lines.get(line).copied().unwrap_or("").to_string())
            }
        }
        Some((_, Part::Base)) if base_shown => {
            SideText::Text(lines.get(line).copied().unwrap_or("").to_string())
        }
        Some((index, Part::Theirs)) if base_shown => {
            kth_base(hunks, lines, index, line - hunk(index).theirs.start)
        }
        _ => SideText::Empty,
    }
}

/// What the right column shows on `line`: their side's line on one of theirs,
/// their name on the `>>>>>>>` row and nothing on ours.
fn right_cell(editor: &ConflictEditor, hunks: &[Hunk], lines: &[&str], line: usize) -> SideText {
    match part_of(hunks, line) {
        None | Some((_, Part::Theirs)) => {
            SideText::Text(lines.get(line).copied().unwrap_or("").to_string())
        }
        Some((index, Part::End)) => SideText::Muted(
            version_note(&editor.theirs).unwrap_or_else(|| hunks[index].theirs_label.clone()),
        ),
        _ => SideText::Empty,
    }
}

/// Why a side's version is not shown: it deleted the file, or the file is
/// past what is read; `None` when there is a version.
fn version_note(version: &VersionText) -> Option<String> {
    match version {
        VersionText::Missing => Some("deleted on this side".to_string()),
        VersionText::TooLarge { size } => Some(format!("{size} bytes, not shown")),
        VersionText::Text(_) => None,
    }
}

/// The `k`-th line of the ancestor section Git wrote into conflict `index`,
/// beside the `k`-th line of a side; nothing when there is no such line.
fn kth_base(hunks: &[Hunk], lines: &[&str], index: usize, k: usize) -> SideText {
    let Some(base) = hunks[index].base.clone() else {
        return SideText::Empty;
    };
    match base
        .start
        .checked_add(k)
        .filter(|line| *line < base.end)
        .and_then(|line| lines.get(line))
    {
        Some(text) => SideText::Text(text.to_string()),
        None => SideText::Empty,
    }
}

/// One row of the result: the side cells, the result cell with its spans and
/// the caret, and the other side. Clicking the row gives the editor the focus
/// and selects the conflict the line is in.
fn line_row(
    view: &Workspace,
    editor: &ConflictEditor,
    line: usize,
    window: &Window,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    let lines = merge_editor::lines(editor.text());
    let hunks = editor.hunks();
    let part = part_of(&hunks, line);
    let selected = part.is_some_and(|(index, _)| index == editor.selected);
    let base_shown = view.merge_base_shown() && editor.three_column;
    let left = left_cell(editor, &hunks, &lines, line, base_shown);
    let right = right_cell(editor, &hunks, &lines, line);
    let focused = view.merge_focus().is_focused(window);
    let caret_bounds = view.merge_caret_bounds_cell();
    div()
        .id(("merge-line", line))
        .h(px(LINE_HEIGHT))
        .w_full()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .bg(match part {
            Some((index, _)) if index == editor.selected => theme::notice_soft(),
            Some(_) => theme::chip(),
            None => theme::surface(),
        })
        .on_click(cx.listener(move |view: &mut Workspace, _, window, cx| {
            view.focus_merge_editor(window, cx);
            view.select_merge_line(line, cx);
        }))
        .children(editor.three_column.then(|| side_cell(left, selected)))
        .child(result_cell(editor, line, part, focused, caret_bounds))
        .children(editor.three_column.then(|| side_cell(right, selected)))
}

/// A side's cell of a row: its line, muted for a label, quieter than the
/// result unless its conflict is the selected one.
fn side_cell(cell: SideText, selected: bool) -> Div {
    div()
        .flex_1()
        .min_w(px(MIN_COLUMN))
        .h_full()
        .px_2()
        .flex()
        .items_center()
        .font_family(MONO.to_string())
        .text_size(px(TEXT_SIZE))
        .line_height(px(LINE_HEIGHT))
        .whitespace_nowrap()
        .truncate()
        .border_l_1()
        .border_color(theme::border())
        .map(|this| match &cell {
            SideText::Empty => this,
            SideText::Muted(_) => this.text_color(theme::text_faint()),
            SideText::Text(_) if selected => this.text_color(theme::text()),
            SideText::Text(_) => this.text_color(theme::text_muted()),
        })
        .child(match cell {
            SideText::Empty => String::new(),
            SideText::Text(text) | SideText::Muted(text) => text,
        })
}

/// The result's cell of a row: the line's spans with the selection and the
/// composition marked, and the caret on the caret's line. The markers are
/// muted, the ancestor's lines quieter than the sides'.
fn result_cell(
    editor: &ConflictEditor,
    line: usize,
    part: Option<(usize, Part)>,
    focused: bool,
    caret_bounds: CaretBounds,
) -> Div {
    let editor = &editor.editor;
    let range = editor.line_range(line).unwrap_or(0..0);
    let color = match part.map(|(_, part)| part) {
        Some(Part::Start | Part::BaseStart | Part::Separator | Part::End) => theme::text_faint(),
        Some(Part::Base) => theme::text_muted(),
        _ => theme::text(),
    };
    let cell = div()
        .flex_1()
        .min_w(px(MIN_COLUMN))
        .h_full()
        .pl_2()
        .flex()
        .items_center()
        .font_family(MONO.to_string())
        .text_size(px(TEXT_SIZE))
        .line_height(px(LINE_HEIGHT))
        .whitespace_nowrap()
        .overflow_hidden();
    let caret_offset =
        (focused && editor.position_of(editor.cursor()).0 == line).then_some(editor.cursor());
    let mut offset = range.start;
    let mut children: Vec<AnyElement> = Vec::new();
    for segment in segments(
        editor.text(),
        range,
        editor.selection(),
        editor.marked_range(),
    ) {
        if caret_offset == Some(offset) {
            children.push(caret(caret_bounds.clone()).into_any_element());
        }
        offset += segment.text.len();
        children.push(span(&segment, color).into_any_element());
    }
    if caret_offset == Some(offset) {
        children.push(caret(caret_bounds).into_any_element());
    }
    cell.children(children)
}

/// One span of the result's text, highlighted for the selection or the
/// composition.
fn span(segment: &Segment, color: Hsla) -> Div {
    div()
        .text_size(px(TEXT_SIZE))
        .line_height(px(LINE_HEIGHT))
        .text_color(color)
        .when(segment.marked, |this| this.bg(theme::mark()))
        .when(segment.selected, |this| this.bg(theme::selection()))
        .child(segment.text.clone())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pitui_core::{CommitHash, GitPath};
    use pitui_git::desktop::merge_ops::{ConflictFile, FileRead};
    use pitui_git::desktop::{Conflict, ConflictKind, Progress, Version};

    use super::{
        Part, SideText, footer_sentence, kth_base, left_cell, part_of, remaining_text, resolved,
        right_cell, short_label, version_note,
    };
    use crate::conflict_editor::{ConflictEditor, VersionText};
    use crate::merge_editor::{self, Choice};
    use crate::state::Session;

    const DIFF3: &str = "shared\n<<<<<<< HEAD\nours one\nours two\n||||||| base\nancestor\n=======\ntheirs\n>>>>>>> topic\ntail\n";

    fn parse(text: &str) -> Vec<merge_editor::Hunk> {
        merge_editor::parse(text).hunks
    }

    fn conflict() -> Conflict {
        Conflict {
            path: GitPath::from("a.txt"),
            kind: ConflictKind::BothModified,
            binary: false,
            base: None,
            ours: Some(Version {
                oid: CommitHash("1".repeat(40)),
                mode: "100644".to_string(),
            }),
            theirs: Some(Version {
                oid: CommitHash("2".repeat(40)),
                mode: "100644".to_string(),
            }),
            extra_stages: 0,
        }
    }

    /// An editor with `text` read as the result, with the three versions.
    fn editor(text: &str) -> ConflictEditor {
        let present = |text: &str| {
            FileRead::Present(ConflictFile {
                bytes: text.as_bytes().to_vec(),
                size: text.len() as u64,
            })
        };
        let mut editor =
            ConflictEditor::opening(conflict(), "HEAD".to_string(), "topic".to_string());
        editor.loaded(&crate::git_io::MergeFileRead {
            result: present(text),
            ours: present("shared\nours one\nours two\ntail\n"),
            theirs: present("shared\ntheirs\ntail\n"),
            base: present("shared\nancestor\ntail\n"),
        });
        editor
    }

    #[test]
    fn every_line_of_a_diff3_conflict_is_named_and_the_rest_is_common() {
        let hunks = parse(DIFF3);
        assert_eq!(hunks.len(), 1);
        // From the `<<<<<<< ` line through the `>>>>>>> ` line, both counted.
        assert_eq!(hunks[0].lines, 1..9);
        assert_eq!(hunks[0].ours, 2..4);
        assert_eq!(hunks[0].base, Some(5..6));
        assert_eq!(hunks[0].theirs, 7..8);
        assert_eq!(part_of(&hunks, 0), None);
        assert_eq!(part_of(&hunks, 1), Some((0, Part::Start)));
        assert_eq!(part_of(&hunks, 2), Some((0, Part::Ours)));
        assert_eq!(part_of(&hunks, 3), Some((0, Part::Ours)));
        assert_eq!(part_of(&hunks, 4), Some((0, Part::BaseStart)));
        assert_eq!(part_of(&hunks, 5), Some((0, Part::Base)));
        assert_eq!(part_of(&hunks, 6), Some((0, Part::Separator)));
        assert_eq!(part_of(&hunks, 7), Some((0, Part::Theirs)));
        assert_eq!(part_of(&hunks, 8), Some((0, Part::End)));
        assert_eq!(part_of(&hunks, 9), None);
        assert_eq!(part_of(&hunks, 10), None);
    }

    #[test]
    fn a_merge_style_conflict_has_no_base() {
        let hunks = parse("a\n<<<<<<< HEAD\no\n=======\nt\n>>>>>>> topic\n");
        assert_eq!(part_of(&hunks, 1), Some((0, Part::Start)));
        assert_eq!(part_of(&hunks, 2), Some((0, Part::Ours)));
        assert_eq!(part_of(&hunks, 3), Some((0, Part::Separator)));
        assert_eq!(part_of(&hunks, 4), Some((0, Part::Theirs)));
        assert_eq!(part_of(&hunks, 5), Some((0, Part::End)));
        assert_eq!(part_of(&hunks, 6), None);
        let two = parse(
            "<<<<<<< a\n1\n=======\n2\n>>>>>>> b\nmid\n<<<<<<< a\n3\n=======\n4\n>>>>>>> b\n",
        );
        // Two conflicts one after the other: the second starts after the
        // first's end marker and the line between them.
        assert_eq!(part_of(&two, 1), Some((0, Part::Ours)));
        assert_eq!(part_of(&two, 2), Some((0, Part::Separator)));
        assert_eq!(part_of(&two, 3), Some((0, Part::Theirs)));
        assert_eq!(part_of(&two, 4), Some((0, Part::End)));
        assert_eq!(part_of(&two, 5), None);
        assert_eq!(part_of(&two, 6), Some((1, Part::Start)));
        assert_eq!(part_of(&two, 7), Some((1, Part::Ours)));
        assert_eq!(part_of(&two, 9), Some((1, Part::Theirs)));
        assert_eq!(part_of(&two, 10), Some((1, Part::End)));
        assert_eq!(part_of(&two, 11), None);
    }

    #[test]
    fn the_sides_show_their_own_lines_and_name_themselves_on_the_markers() {
        let hunks = parse(DIFF3);
        let editor = editor(DIFF3);
        let lines = merge_editor::lines(DIFF3);
        let text = |line: &str| SideText::Text(line.to_string());
        // A common line reads the same on both sides.
        assert_eq!(left_cell(&editor, &hunks, &lines, 0, false), text(lines[0]));
        assert_eq!(right_cell(&editor, &hunks, &lines, 0), text(lines[0]));
        assert_eq!(left_cell(&editor, &hunks, &lines, 9, false), text(lines[9]));
        assert_eq!(
            left_cell(&editor, &hunks, &lines, 1, false),
            SideText::Muted("HEAD".to_string())
        );
        assert_eq!(
            right_cell(&editor, &hunks, &lines, 8),
            SideText::Muted("topic".to_string())
        );
        assert_eq!(
            left_cell(&editor, &hunks, &lines, 2, false),
            text("ours one")
        );
        assert_eq!(
            left_cell(&editor, &hunks, &lines, 3, false),
            text("ours two")
        );
        assert_eq!(right_cell(&editor, &hunks, &lines, 2), SideText::Empty);
        assert_eq!(
            left_cell(&editor, &hunks, &lines, 7, false),
            SideText::Empty
        );
        assert_eq!(right_cell(&editor, &hunks, &lines, 7), text("theirs"));
        for line in 4..=6 {
            assert_eq!(
                left_cell(&editor, &hunks, &lines, line, false),
                SideText::Empty,
                "line {line}"
            );
            assert_eq!(
                right_cell(&editor, &hunks, &lines, line),
                SideText::Empty,
                "line {line}"
            );
        }
    }

    #[test]
    fn the_base_column_shows_the_ancestor_beside_each_side_by_index() {
        let hunks = parse(DIFF3);
        let editor = editor(DIFF3);
        let lines = merge_editor::lines(DIFF3);
        // Ours has two lines, the ancestor one: the second of ours has nothing
        // beside it, and the common lines show nothing in the base column.
        assert_eq!(
            left_cell(&editor, &hunks, &lines, 2, true),
            SideText::Text("ancestor".to_string())
        );
        assert_eq!(left_cell(&editor, &hunks, &lines, 3, true), SideText::Empty);
        assert_eq!(
            left_cell(&editor, &hunks, &lines, 5, true),
            SideText::Text("ancestor".to_string())
        );
        assert_eq!(
            left_cell(&editor, &hunks, &lines, 7, true),
            SideText::Text("ancestor".to_string())
        );
        assert_eq!(left_cell(&editor, &hunks, &lines, 0, true), SideText::Empty);
        assert_eq!(
            kth_base(&hunks, &lines, 0, 0),
            SideText::Text("ancestor".to_string())
        );
        let plain = parse("<<<<<<< a\n1\n=======\n2\n>>>>>>> b\n");
        assert_eq!(
            kth_base(
                &plain,
                &["<<<<<<< a", "1", "=======", "2", ">>>>>>> b"],
                0,
                0
            ),
            SideText::Empty
        );
    }

    #[test]
    fn a_side_without_a_version_says_so_on_its_marker() {
        let mut editor = editor(DIFF3);
        editor.ours = VersionText::Missing;
        let hunks = parse(DIFF3);
        assert_eq!(
            left_cell(&editor, &hunks, &[], 1, false),
            SideText::Muted("deleted on this side".to_string())
        );
        editor.theirs = VersionText::TooLarge { size: 4096 };
        assert_eq!(
            right_cell(&editor, &hunks, &[], 8),
            SideText::Muted("4096 bytes, not shown".to_string())
        );
        assert_eq!(version_note(&VersionText::Text(String::new())), None);
    }

    #[test]
    fn the_header_and_the_footer_speak_of_counts_and_names() {
        assert_eq!(remaining_text(0, false), "No conflict left in the text");
        assert_eq!(remaining_text(1, false), "1 conflict left");
        assert_eq!(remaining_text(3, false), "3 conflicts left");
        assert!(remaining_text(2, true).starts_with("Staged outside"));
        assert_eq!(short_label("HEAD"), "HEAD");
        assert_eq!(short_label("the stash"), "the stash");
        assert_eq!(short_label("origin/feature/x"), "x");
        let editor = editor(DIFF3);
        assert_eq!(
            footer_sentence(&editor, false),
            (
                "1 conflict left; settle it before saving.".to_string(),
                false
            )
        );
        let mut settled = editor.clone();
        assert!(settled.choose_all(Choice::Theirs));
        assert_eq!(
            footer_sentence(&settled, false),
            (
                "Save & Resolve writes the file and stages the path; nothing is committed."
                    .to_string(),
                false
            )
        );
        assert_eq!(
            footer_sentence(&settled, true).0,
            "The path is staged as resolved; close the editor with \u{d7}."
        );
        let mut failed = settled.clone();
        failed.failed("The file changed on disk since it was read".to_string());
        assert_eq!(
            footer_sentence(&failed, false),
            (
                "The file changed on disk since it was read".to_string(),
                true
            )
        );
        let mut unclosed = editor;
        assert!(unclosed.editor.set_text("a\n<<<<<<< HEAD\no\n"));
        assert_eq!(
            footer_sentence(&unclosed, false).0,
            "A conflict marker on line 2 is never closed; edit the text to close or remove it."
        );
    }

    #[test]
    fn a_path_is_resolved_once_the_load_no_longer_lists_it_as_unmerged() {
        let mut session = Session::initial(PathBuf::from("/tmp/repo"));
        let editor = editor(DIFF3);
        assert!(
            resolved(&session, &editor),
            "nothing unmerged, nothing to save"
        );
        session.apply_progress(Progress::None, vec![conflict()]);
        assert!(!resolved(&session, &editor));
        session.apply_progress(Progress::None, Vec::new());
        assert!(resolved(&session, &editor));
    }
}
