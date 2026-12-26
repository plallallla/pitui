//! The patch column as it is drawn: line numbers, change backgrounds, inline
//! highlights, hunk headers, hunk marks on the scrollbar, the header strip, and
//! the chosen lines — their gutters, the buttons of a hunk and the strip that
//! says what the choice may do.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollStrategy, SharedString, Stateful, TextRun,
    UniformListScrollHandle, Window, canvas, div, fill, font, point, prelude::*, px, uniform_list,
};
use pitui_core::DiffCellKind;
use pitui_git::desktop::{ChangeKind, DiffEnd, MAX_PATCH_BYTES, PatchContext};

use crate::details::status_color;
use crate::diff_state::{
    DiffCell, DiffLayout, DiffOptions, DiffRow, DiffTarget, DiffView, FindState, NoNewline,
};
use crate::file_tree::FileEntry;
use crate::image_state::{ImageMode, ImageStatus};
use crate::image_view::{self, Images};
use crate::selection::{Ops, Selection};
use crate::syntax::{Scope, Span};
use crate::theme;

/// Height of one row of the patch, and the line height its text draws at.
pub const LINE_HEIGHT: f32 = 20.0;
/// Size of the monospace text of the rows.
pub const FONT_SIZE: f32 = 13.0;
/// The monospace family of the rows: Menlo on macOS, Consolas elsewhere.
const MONO: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "Consolas"
};
/// Height of the strip above the patch.
pub(crate) const HEADER_HEIGHT: f32 = 32.0;
/// Width of the `+`/`-` marker column of a row.
const MARKER_WIDTH: f32 = 16.0;
/// Padding a line-number cell keeps around its digits.
const NUMBER_PADDING: f32 = 8.0;
/// Padding on the right of the text of a row, so it never touches the edge.
const TEXT_PADDING: f32 = 16.0;
/// Width of the strip hunk marks are painted into.
const MARK_STRIP_WIDTH: f32 = 12.0;
/// Shortest mark a hunk draws, so a thin hunk stays clickable.
const MIN_MARK: f32 = 3.0;
/// Height of the find bar floating over the patch.
const FIND_BAR_HEIGHT: f32 = 30.0;

/// Height of the strip of the chosen lines.
const STRIP_HEIGHT: f32 = 32.0;
/// Line numbers the wrap budget plans for; a wider patch loses a column or
/// two of it, not the layout.
const WRAP_DIGITS: u32 = 4;
/// Below this many columns a wrapped row holds nothing readable, so the rows
/// scroll instead.
const MIN_WRAP_COLUMNS: usize = 8;
/// The faint word a side without a trailing newline ends with.
const NO_NEWLINE: &str = "no newline at end of file";

/// Scroll state the host keeps between frames: the handle of the list plus the
/// measurement of its content, so horizontal extent survives a repaint and a
/// per-file position can be remembered and restored.
#[derive(Clone, Default)]
pub struct DiffScrolls {
    /// Handle of the patch list.
    pub list: UniformListScrollHandle,
    /// `(rows, bytes, widest)` of the last measurement, so a static patch is
    /// walked once instead of per frame.
    widest: Cell<(usize, usize, usize)>,
    /// The gutter a press that chooses a line is held on, between the press
    /// and the release; shared with the row listeners of every frame.
    pub drag: Drag,
}

impl DiffScrolls {
    /// The first row of the viewport, for the host to remember per file.
    pub fn scroll_row(&self) -> usize {
        let scrolled = -f32::from(self.list.0.borrow().base_handle.offset().y);
        (scrolled.max(0.0) / LINE_HEIGHT) as usize
    }

    /// Brings `row` to the top of the viewport: a hunk jump or a restored
    /// position. Deferred to the next layout.
    pub fn scroll_to_row(&self, row: usize) {
        self.list.scroll_to_item_strict(row, ScrollStrategy::Top);
    }

    /// Columns of the widest line of the patch, remembered between frames: the
    /// measurement walks every byte of the patch, too much for a scroll.
    fn widest_columns(&self, rows: &[DiffRow]) -> usize {
        let bytes: usize = rows.iter().map(row_bytes).sum();
        let (rows_before, bytes_before, widest) = self.widest.get();
        if rows_before == rows.len() && bytes_before == bytes {
            return widest;
        }
        let widest = rows
            .iter()
            .map(|row| {
                line_columns(&row.left.text).max(
                    row.right
                        .as_ref()
                        .map_or(0, |cell| line_columns(&cell.text)),
                )
            })
            .max()
            .unwrap_or(0);
        self.widest.set((rows.len(), bytes, widest));
        widest
    }
}

/// What the host does about a control of the column: it applies the change to
/// its `DiffView` and repaints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiffAction {
    ToggleLayout,
    CycleContext,
    ToggleIgnoreSpace,
    ToggleWrap,
    ToggleWhitespace,
    ToggleInline,
    ToggleSyntax,
    FindNext,
    FindPrev,
    HunkPrev,
    HunkNext,
    Retry,
    CloseFind,
    /// The gutter of the cell of `side` at `row` was pressed on: a plain press
    /// chooses that line, a command-press toggles it and a shift-press grows
    /// the selection to it.
    SelectLine {
        row: usize,
        side: usize,
        extend: bool,
        toggle: bool,
    },
    /// The press that chose a line moved over the cell of `side` at `row`: the
    /// selection grows to it.
    ExtendLine {
        row: usize,
        side: usize,
    },
    /// The header of `hunk` was clicked: every change line of the hunk joins
    /// the selection.
    SelectHunk(usize),
    /// The button of `hunk`'s header that stages the hunk.
    StageHunk(usize),
    /// The button of `hunk`'s header that unstages the hunk.
    UnstageHunk(usize),
    /// The button of `hunk`'s header that discards the hunk, after a question.
    DiscardHunk(usize),
    /// The selection strip's button that stages the chosen lines.
    StageLines,
    /// The selection strip's button that unstages the chosen lines.
    UnstageLines,
    /// The selection strip's button that discards the chosen lines, after a
    /// question.
    DiscardLines,
    /// The strip's button for the lines chosen on `side` (`0` the old file,
    /// `1` the new one): their history is listed.
    HistoryOfLines {
        side: usize,
    },
    /// The header's button that puts the path of the file on screen on the
    /// clipboard: relative to the repository, or absolute.
    CopyPath {
        absolute: bool,
    },
    /// The header's button that saves a copy of the file as a commit holds
    /// it, outside the working tree.
    SaveCopy,
    /// The selection strip's close button: the choice is forgotten.
    ClearSelection,
    /// The header of a binary file's pictures: show them in `mode`.
    ImageMode(ImageMode),
    /// The divider of a swipe moved to `fraction` of the width from the left.
    Swipe {
        fraction: f32,
    },
    /// The pictures of the binary file are asked for again after Git failed.
    RetryImage,
    /// The file on screen is revealed in the system's file manager.
    RevealFile,
}

/// Reads the rows of the visible range out of the host view while the list
/// paints: the host owns the `DiffView`, so the column borrows rows instead of
/// keeping a copy of the whole patch.
pub type RowSource<V> = Rc<dyn Fn(&V, Range<usize>, &App) -> Vec<DiffRow> + 'static>;

/// What the host knows about the chosen lines: which change lines are chosen,
/// as `(hunk, line)` pairs, and what the choice may do — [`Ops`] when the
/// comparison allows something, or the sentence saying why nothing is allowed.
#[derive(Clone, Debug)]
pub struct LineSelections {
    pub chosen: Selection,
    pub ops: Result<Ops, String>,
    /// The file lines chosen on each side, old first; `None` where nothing
    /// chosen shows on that side.
    pub history: [Option<(u32, u32)>; 2],
}

impl Default for LineSelections {
    /// Nothing chosen and nothing to do, for a patch lines cannot be chosen in.
    fn default() -> Self {
        Self {
            chosen: Selection::default(),
            ops: Err(String::new()),
            history: [None, None],
        }
    }
}

/// Reads the chosen lines out of the host view while the list paints.
pub type LineSource<V> = Rc<dyn Fn(&V, &App) -> LineSelections + 'static>;

/// Where a press on a gutter is held between the press and the release, so a
/// move over other rows grows the selection from it; `(row, side)`.
pub type Drag = Rc<Cell<Option<(usize, usize)>>>;

/// The modifiers of a press on a gutter, as the two switches of
/// [`DiffAction::SelectLine`]: the platform's multi-select modifier toggles the
/// line, Shift grows the selection to it.
pub fn line_click(event: &MouseDownEvent) -> (bool, bool) {
    let modifiers = event.modifiers;
    let toggle = if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    };
    (modifiers.shift, toggle)
}

/// The host callback every control of the column reports its [`DiffAction`]
/// to, shared by the controls through an `Rc`.
pub(crate) type OnAction<V> = Rc<dyn Fn(&mut V, DiffAction, &mut Window, &mut Context<V>)>;

/// What the gutters of the rows share: where a press on one is held until the
/// release, and where every action of the rows goes.
struct Gutter<V: 'static> {
    drag: Drag,
    on_action: OnAction<V>,
}

impl<V: 'static> Clone for Gutter<V> {
    fn clone(&self) -> Self {
        Self {
            drag: self.drag.clone(),
            on_action: self.on_action.clone(),
        }
    }
}

/// What the list reads while it paints: the rows of the visible range, the
/// chosen lines with what they may do, and the gutters' state.
struct Sources<V: 'static> {
    rows: RowSource<V>,
    lines: LineSource<V>,
    gutter: Gutter<V>,
}

/// The patch column: the header strip on top, the rows below, the hunk marks
/// on the right edge of the rows, and — where lines may be chosen — the
/// buttons of each hunk and the strip that floats over the rows and says what
/// the chosen lines may do.
///
/// The host owns the `DiffView`, so it hands over
///
/// * `row_source`, which reads rows for the visible range while the list
///   paints — never the whole patch per frame;
/// * `lines`, which reads the chosen lines and what they may do while the list
///   paints (its `ops` is an `Err` where nothing may be done with them);
/// * `on_action`, which receives every [`DiffAction`] of the header strip, of
///   the column's own retry button, of the gutters, of the hunk buttons and of
///   the selection strip;
/// * `scrolls`, which it keeps between frames and consults for the per-file
///   scroll memory: `scroll_row()` to remember the position, `scroll_to_row`
///   to restore it or to jump to a hunk or a find match, and the gutter a
///   press is held on while a selection is dragged;
/// * `images`, what a binary file's pictures are drawn with — `None` where
///   the host keeps none, in which case a binary file gets a word only.
///
/// The find bar is a separate [`render_find_bar`] the host overlays when its
/// find field is open.
#[allow(clippy::too_many_arguments)]
pub fn render_diff<V: 'static>(
    diff: &DiffView,
    scrolls: &DiffScrolls,
    window: &Window,
    images: Option<Images<'_>>,
    lines: LineSource<V>,
    row_source: RowSource<V>,
    on_action: impl Fn(&mut V, DiffAction, &mut Window, &mut Context<V>) + 'static,
    cx: &Context<V>,
) -> Div {
    let on_action: OnAction<V> = Rc::new(on_action);
    let sources = Sources {
        rows: row_source,
        lines,
        gutter: Gutter {
            drag: scrolls.drag.clone(),
            on_action,
        },
    };
    let options = diff.options();
    let char_width = char_width(window);
    let number_width =
        digits_of(number_digits(diff.rows())) as f32 * char_width + NUMBER_PADDING * 2.0;
    let columns = scrolls.widest_columns(diff.rows());
    let metrics = Metrics {
        number_width,
        content_width: content_width(options.layout, number_width, columns, char_width),
    };
    div()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .child(header_strip(
            diff,
            images.as_ref(),
            sources.gutter.on_action.clone(),
            cx,
        ))
        .child(rows_area(
            diff,
            images.as_ref(),
            scrolls,
            &sources,
            options,
            metrics,
            cx,
        ))
}

/// The find bar that floats over the patch: the field the host renders and
/// focuses, the position of the current match, and the step and close buttons,
/// whose [`DiffAction`]s go to `on_action`.
pub fn render_find_bar<V: 'static>(
    diff: &DiffView,
    input: impl IntoElement,
    on_action: impl Fn(&mut V, DiffAction, &mut Window, &mut Context<V>) + 'static,
    cx: &Context<V>,
) -> Div {
    let on_action: OnAction<V> = Rc::new(on_action);
    div()
        .absolute()
        .top(px(6.0))
        .right(px(12.0))
        .h(px(FIND_BAR_HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_2()
        .rounded(px(6.0))
        .bg(theme::topbar())
        .border_1()
        .border_color(theme::border())
        .child(input)
        .children(match_position(diff.find()).map(theme::hint))
        .child(theme::tab_button(
            "find-prev",
            "\u{25b2}",
            action_listener(DiffAction::FindPrev, on_action.clone(), cx),
        ))
        .child(theme::tab_button(
            "find-next",
            "\u{25bc}",
            action_listener(DiffAction::FindNext, on_action.clone(), cx),
        ))
        .child(theme::tab_button(
            "find-close",
            "\u{00d7}",
            action_listener(DiffAction::CloseFind, on_action, cx),
        ))
}

/// The wrap budget in columns the rows get at `width` pixels: the gutters and
/// markers of the layout come off first, and a split column shares what is
/// left between its two sides. `None` while the column is not drawn or too
/// narrow to wrap into.
pub fn wrap_columns(width: Pixels, layout: DiffLayout, window: &Window) -> Option<usize> {
    let width = f32::from(width);
    if width <= 0.0 {
        return None;
    }
    let char_width = char_width(window);
    let number = WRAP_DIGITS as f32 * char_width + NUMBER_PADDING * 2.0;
    let columns = match layout {
        DiffLayout::Unified => width - number * 2.0 - MARKER_WIDTH - TEXT_PADDING - 2.0,
        DiffLayout::SideBySide => (width - 1.0) / 2.0 - number - MARKER_WIDTH - TEXT_PADDING - 2.0,
    } / char_width;
    (columns as usize >= MIN_WRAP_COLUMNS).then_some(columns as usize)
}

/// `(top, height)` of one mark per hunk of `hunk_rows`, in strip pixels.
///
/// A mark sits where its hunk header row is on screen, so the marks travel
/// with the scroll; one that left the view clamps to the edge it went over,
/// which still points at the hunk beyond it. A strip with fewer than two hunks
/// draws nothing, and neither does an empty view.
pub fn hunk_marks(
    hunk_rows: &[usize],
    total_rows: usize,
    scroll_row: f32,
    viewport_height: f32,
    row_height: f32,
) -> Vec<(f32, f32)> {
    if hunk_rows.len() < 2 || total_rows == 0 || viewport_height <= 0.0 || row_height <= 0.0 {
        return Vec::new();
    }
    let strip = viewport_height.max(row_height);
    hunk_rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let row = (*row).min(total_rows - 1);
            let next = hunk_rows
                .get(index + 1)
                .copied()
                .unwrap_or(total_rows)
                .max(row + 1);
            let top = ((row as f32 - scroll_row) * row_height).clamp(0.0, strip - MIN_MARK);
            let height = ((next - row) as f32 * row_height).clamp(MIN_MARK, strip - top);
            (top, height)
        })
        .collect()
}

/// Columns a line occupies in the monospace grid: one per character and two
/// for the full-width scripts, the same count the wrapping budget uses.
pub fn line_columns(text: &str) -> usize {
    text.chars()
        .map(|character| if is_wide(character) { 2 } else { 1 })
        .sum()
}

/// The line with its spaces drawn: every space becomes `·`, so trailing and
/// doubled whitespace is visible. Tabs are already expanded upstream.
pub fn visible_whitespace(text: &str) -> Cow<'_, str> {
    if text.contains(' ') {
        Cow::Owned(text.replace(' ', "\u{b7}"))
    } else {
        Cow::Borrowed(text)
    }
}

/// Column widths the rows lay out at, measured once per frame.
#[derive(Clone, Copy)]
struct Metrics {
    /// Width of a line-number cell: the widest number and its padding.
    number_width: f32,
    /// Width the content draws at when lines run free.
    content_width: f32,
}

/// What the rows of one frame paint with: the option switches, the find state
/// and the chosen lines, so the row builders stay free of the host view.
#[derive(Clone)]
struct Paint {
    show_whitespace: bool,
    number_width: f32,
    find: Rc<FindState>,
    /// Which cells the no-newline hint ends.
    newline: NewlineMarks,
    /// The chosen lines of this frame and what they may do.
    selection: LineSelections,
}

/// The cells the no-newline hint ends: one per side of the patch that lacks a
/// trailing newline, as `(row, side)` with side `0` for the left/old cell and
/// `1` for the right/new one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct NewlineMarks {
    old: Option<(usize, usize)>,
    new: Option<(usize, usize)>,
}

impl NewlineMarks {
    /// Whether the cell at `(row, side)` carries the hint.
    fn covers(self, row: usize, side: usize) -> bool {
        self.old == Some((row, side)) || self.new == Some((row, side))
    }
}

/// Which cells the no-newline hint ends: the last line of each side that
/// lacks the trailing newline — the last deletion and the last addition in
/// unified layout, the last row whose side carries a line in side-by-side —
/// and the first piece of that line when it wraps.
fn newline_mark(rows: &[DiffRow], sides: NoNewline, layout: DiffLayout) -> NewlineMarks {
    let unified = |kind: DiffCellKind| {
        rows.iter()
            .rposition(|row| {
                row.header.is_none() && !row.left.continuation && row.left.kind == kind
            })
            .map(|row| (row, 0))
    };
    let split = |side: usize| {
        rows.iter()
            .rposition(|row| {
                row.header.is_none()
                    && match (side, row.right.as_ref()) {
                        (0, _) => !row.left.continuation && row.left.kind != DiffCellKind::Empty,
                        (1, Some(right)) => {
                            !right.continuation && right.kind != DiffCellKind::Empty
                        }
                        _ => false,
                    }
            })
            .map(|row| (row, side))
    };
    let (old, new) = match layout {
        DiffLayout::Unified => (
            sides.old.then(|| unified(DiffCellKind::Deleted)).flatten(),
            sides.new.then(|| unified(DiffCellKind::Added)).flatten(),
        ),
        DiffLayout::SideBySide => (
            sides.old.then(|| split(0)).flatten(),
            sides.new.then(|| split(1)).flatten(),
        ),
    };
    NewlineMarks { old, new }
}

/// The strip above the patch: the file and what happened to it, the notices of
/// its patch, and the options that shape the rows — or, for a binary file with
/// pictures, what the pictures are and the modes they draw in.
fn header_strip<V: 'static>(
    diff: &DiffView,
    images: Option<&Images<'_>>,
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Div {
    let options = diff.options();
    let mut head: Vec<AnyElement> = Vec::new();
    if let Some(target) = diff.target() {
        head.push(
            theme::badge(
                target.entry.kind.letter().to_string(),
                status_color(target.entry.kind),
                theme::chip(),
            )
            .into_any_element(),
        );
        head.push(
            div()
                .min_w(px(0.0))
                .max_w(px(420.0))
                .truncate()
                .text_size(px(11.0))
                .text_color(theme::text())
                .child(path_text(&target.entry))
                .into_any_element(),
        );
        // The ways to the file itself: its path for the clipboard, and a
        // copy of the file as a commit holds it, which never lands in the
        // working tree.
        head.push(
            option_button(
                "diff-copy-path",
                "Copy Path",
                false,
                DiffAction::CopyPath { absolute: false },
                on_action.clone(),
                cx,
            )
            .into_any_element(),
        );
        head.push(
            option_button(
                "diff-copy-absolute",
                "Copy Absolute Path",
                false,
                DiffAction::CopyPath { absolute: true },
                on_action.clone(),
                cx,
            )
            .into_any_element(),
        );
        if held_by_a_commit(target) {
            head.push(
                option_button(
                    "diff-save-copy",
                    "Save As\u{2026}",
                    false,
                    DiffAction::SaveCopy,
                    on_action.clone(),
                    cx,
                )
                .into_any_element(),
            );
        }
        // What the patch says about the file beyond which lines moved.
        if let Some((old, new)) = diff.mode_change() {
            head.push(
                theme::badge(mode_text((old, new)), theme::text_muted(), theme::chip())
                    .into_any_element(),
            );
        }
        if diff.is_symlink() {
            head.push(
                theme::badge("Symlink", theme::accent(), theme::accent_soft()).into_any_element(),
            );
        }
        if diff.is_gitlink() {
            head.push(
                theme::badge("Submodule", theme::accent(), theme::accent_soft()).into_any_element(),
            );
        }
        if let Some(renamed) = renamed_text(diff.similarity()) {
            head.push(theme::badge(renamed, theme::text_muted(), theme::chip()).into_any_element());
        }
        if diff.header_only() {
            head.push(theme::hint("No content changes").into_any_element());
        }
        if diff.rows().is_empty() && (diff.no_newline().old || diff.no_newline().new) {
            head.push(theme::hint(NO_NEWLINE).into_any_element());
        }
    }
    if let Some(sizes) = sizes_text(diff.sizes()) {
        head.push(theme::hint(sizes).into_any_element());
    }
    if diff.pending() {
        head.push(theme::hint("Loading…").into_any_element());
    }
    if let Some(failure) = diff.failure() {
        head.push(
            div()
                .min_w(px(0.0))
                .max_w(px(280.0))
                .truncate()
                .text_size(px(11.0))
                .text_color(theme::danger())
                .child(failure.to_string())
                .into_any_element(),
        );
        head.push(
            option_button(
                "diff-retry",
                "Retry",
                false,
                DiffAction::Retry,
                on_action.clone(),
                cx,
            )
            .into_any_element(),
        );
    }
    if shows_pictures(diff, images) {
        // The pictures say more about the file than the word does.
        let pictures = images.is_some_and(|images| {
            head.extend(image_view::header_badges(images.image));
            images.image.status() == ImageStatus::Ready
        });
        if !pictures {
            head.push(theme::hint("Binary file").into_any_element());
        }
    }
    if diff.truncated() {
        head.push(theme::hint(truncated_text()).into_any_element());
    }

    let mut tail: Vec<AnyElement> = Vec::new();
    if shows_pictures(diff, images) {
        // Nothing of the text options applies to a binary file: its pictures'
        // modes and the way to the file do.
        match images {
            Some(images) => tail.extend(image_view::header_controls(images.image, on_action, cx)),
            None => tail.push(
                option_button(
                    "binary-reveal",
                    image_view::reveal_label(),
                    false,
                    DiffAction::RevealFile,
                    on_action,
                    cx,
                )
                .into_any_element(),
            ),
        }
        return header_frame(head, tail);
    }
    let (added, deleted) = change_counts(diff.rows());
    if added + deleted > 0 {
        tail.push(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .gap_1()
                .child(count_text(format!("+{added}"), theme::success()))
                .child(count_text(format!("\u{2212}{deleted}"), theme::danger()))
                .into_any_element(),
        );
    }
    tail.push(
        option_button(
            "diff-layout",
            match options.layout {
                DiffLayout::Unified => "Unified",
                DiffLayout::SideBySide => "Side by side",
            },
            false,
            DiffAction::ToggleLayout,
            on_action.clone(),
            cx,
        )
        .into_any_element(),
    );
    tail.push(
        option_button(
            "diff-context",
            context_label(options.context),
            false,
            DiffAction::CycleContext,
            on_action.clone(),
            cx,
        )
        .into_any_element(),
    );
    tail.push(
        option_button(
            "diff-ignore-space",
            "Ignore space",
            options.ignore_space,
            DiffAction::ToggleIgnoreSpace,
            on_action.clone(),
            cx,
        )
        .into_any_element(),
    );
    tail.push(
        option_button(
            "diff-wrap",
            "Wrap",
            options.wrap,
            DiffAction::ToggleWrap,
            on_action.clone(),
            cx,
        )
        .into_any_element(),
    );
    tail.push(
        option_button(
            "diff-whitespace",
            "Whitespace",
            options.show_whitespace,
            DiffAction::ToggleWhitespace,
            on_action.clone(),
            cx,
        )
        .into_any_element(),
    );
    tail.push(
        option_button(
            "diff-inline",
            "Inline",
            options.inline_highlight,
            DiffAction::ToggleInline,
            on_action.clone(),
            cx,
        )
        .into_any_element(),
    );
    tail.push(
        option_button(
            "diff-syntax",
            "Syntax",
            options.syntax,
            DiffAction::ToggleSyntax,
            on_action.clone(),
            cx,
        )
        .into_any_element(),
    );
    tail.push(
        theme::tab_button(
            "hunk-prev",
            "\u{25b2}",
            action_listener(DiffAction::HunkPrev, on_action.clone(), cx),
        )
        .into_any_element(),
    );
    tail.push(
        theme::tab_button(
            "hunk-next",
            "\u{25bc}",
            action_listener(DiffAction::HunkNext, on_action, cx),
        )
        .into_any_element(),
    );

    header_frame(head, tail)
}

/// The strip itself: what the file is on the left, what can be done about it
/// on the right.
fn header_frame(head: Vec<AnyElement>, tail: Vec<AnyElement>) -> Div {
    div()
        .flex_none()
        .h(px(HEADER_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .bg(theme::topbar())
        .border_b_1()
        .border_color(theme::border())
        .children(head)
        .child(div().flex_1().min_w(px(0.0)))
        .children(tail)
}

/// A flat button of the options; `active` fills it with the accent, so an
/// option that is on reads as on.
pub(crate) fn option_button<V: 'static>(
    id: &'static str,
    label: impl Into<SharedString>,
    active: bool,
    action: DiffAction,
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Stateful<Div> {
    theme::button(id, label, active, action_listener(action, on_action, cx))
}

/// The click listener of every control of the column: it reports `action` to
/// the host, which owns what the option changes.
fn action_listener<V: 'static>(
    action: DiffAction,
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |view, _: &ClickEvent, window, cx| on_action(view, action, window, cx))
}

/// Whether a commit holds the file on screen, so a copy of it can be saved:
/// the new side's commit, or the old side's for a file the new side deleted.
fn held_by_a_commit(target: &DiffTarget) -> bool {
    match target.entry.kind {
        ChangeKind::Deleted => matches!(target.base, DiffEnd::Commit(_)),
        _ => matches!(target.target, DiffEnd::Commit(_)),
    }
}

/// Whether the file on screen is shown as its pictures: a patch that says
/// binary, or one on its way for a file whose pictures are already on screen
/// — a refresh reads the same patch again, and they stay until it lands.
fn shows_pictures(diff: &DiffView, images: Option<&Images<'_>>) -> bool {
    diff.binary()
        || (diff.pending()
            && images.is_some_and(|images| {
                images.image.status() == ImageStatus::Ready
                    && images.image.target() == diff.target()
            }))
}

/// The area under the header: the rows when there is a patch to show, the
/// pictures of a binary file, else a quiet word about why there is none.
fn rows_area<V: 'static>(
    diff: &DiffView,
    images: Option<&Images<'_>>,
    scrolls: &DiffScrolls,
    sources: &Sources<V>,
    options: DiffOptions,
    metrics: Metrics,
    cx: &Context<V>,
) -> Div {
    if shows_pictures(diff, images) {
        return match images {
            Some(images) => image_view::render_images(
                images,
                diff.sizes(),
                sources.gutter.on_action.clone(),
                cx,
            ),
            None => empty_state(vec![theme::hint("Binary file").into_any_element()]),
        };
    }
    if diff.pending() {
        return empty_state(vec![theme::hint("Loading…").into_any_element()]);
    }
    if let Some(failure) = diff.failure() {
        return failure_state(
            failure,
            DiffAction::Retry,
            sources.gutter.on_action.clone(),
            cx,
        );
    }
    if diff.rows().is_empty() {
        return empty_state(vec![theme::hint("No differences").into_any_element()]);
    }
    list_area(diff, scrolls, sources, options, metrics, cx)
}

/// The rows: an outer horizontal scroll the list rides in when lines run
/// free, the virtualized list itself, the hunk marks on the right edge, and
/// over them the strip of the chosen lines while there are any.
fn list_area<V: 'static>(
    diff: &DiffView,
    scrolls: &DiffScrolls,
    sources: &Sources<V>,
    options: DiffOptions,
    metrics: Metrics,
    cx: &Context<V>,
) -> Div {
    let paint = Paint {
        show_whitespace: options.show_whitespace,
        number_width: metrics.number_width,
        find: Rc::new(diff.find().clone()),
        newline: newline_mark(diff.rows(), diff.no_newline(), options.layout),
        selection: LineSelections::default(),
    };
    let hunk_rows: Rc<Vec<usize>> = Rc::new(
        (0..diff.hunks().len())
            .filter_map(|index| diff.hunk_row(index))
            .collect(),
    );
    let selection = (sources.lines)(cx.entity().read(cx), cx);
    let paint_lines = sources.lines.clone();
    let paint_gutter = sources.gutter.clone();
    let row_source = sources.rows.clone();
    div()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .child(
            div()
                .id("diff-scroll")
                .h_full()
                .min_w(px(0.0))
                .when(!options.wrap, |scroll| {
                    scroll.overflow_x_scroll().restrict_scroll_to_axis()
                })
                .child(
                    div()
                        .h_full()
                        .when(options.wrap, |content| content.w_full().min_w(px(0.0)))
                        .when(!options.wrap, |content| {
                            content.w(px(metrics.content_width))
                        })
                        .child(
                            uniform_list("diff-rows", diff.rows().len(), {
                                cx.processor(move |view, range: Range<usize>, window, cx| {
                                    let first = range.start;
                                    let mut paint = paint.clone();
                                    paint.selection = paint_lines(view, cx);
                                    drag_ends_on_release(window, &paint_gutter.drag);
                                    row_source(view, range, cx)
                                        .into_iter()
                                        .enumerate()
                                        .map(|(offset, row)| {
                                            diff_row(
                                                &row,
                                                &paint,
                                                first + offset,
                                                &paint_gutter,
                                                cx,
                                            )
                                        })
                                        .collect::<Vec<AnyElement>>()
                                })
                            })
                            .size_full()
                            .track_scroll(&scrolls.list),
                        ),
                ),
        )
        .children(
            (hunk_rows.len() > 1)
                .then(|| hunk_strip(scrolls.clone(), hunk_rows.clone(), diff.rows().len())),
        )
        .when(!selection.chosen.is_empty(), |area| {
            // The band spans the rows but listens to nothing, so the rows under
            // it still take the pointer; only the strip in the middle does.
            area.child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(selection_strip(
                        &selection,
                        sources.gutter.on_action.clone(),
                        cx,
                    )),
            )
        })
}

/// Lets a press go when the button is released, wherever it is released, and
/// forgets an older press before a new one reaches the gutters: the window's
/// listeners run before those of the rows.
fn drag_ends_on_release(window: &mut Window, drag: &Drag) {
    let released = drag.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, _, _, _| {
        if event.button == MouseButton::Left {
            released.set(None);
        }
    });
    let pressed = drag.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, _, _, _| {
        if event.button == MouseButton::Left {
            pressed.set(None);
        }
    });
}

/// The strip over the rows while lines are chosen: what is chosen, a button
/// per thing the choice may do, and the close button that forgets the choice.
/// The strip itself takes the pointer back, since the strip's parent lets it
/// pass through to the rows.
fn selection_strip<V: 'static>(
    selection: &LineSelections,
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Stateful<Div> {
    let mut buttons: Vec<AnyElement> = Vec::new();
    match &selection.ops {
        Ok(ops) => {
            if ops.stage {
                buttons.push(
                    theme::button(
                        "stage-lines",
                        "Stage lines",
                        true,
                        action_listener(DiffAction::StageLines, on_action.clone(), cx),
                    )
                    .into_any_element(),
                );
            }
            if ops.unstage {
                buttons.push(
                    theme::button(
                        "unstage-lines",
                        "Unstage lines",
                        true,
                        action_listener(DiffAction::UnstageLines, on_action.clone(), cx),
                    )
                    .into_any_element(),
                );
            }
            if ops.discard {
                buttons.push(
                    theme::button(
                        "discard-lines",
                        "Discard\u{2026}",
                        false,
                        action_listener(DiffAction::DiscardLines, on_action.clone(), cx),
                    )
                    .into_any_element(),
                );
            }
        }
        Err(why) if !why.is_empty() => buttons.push(theme::hint(why.clone()).into_any_element()),
        Err(_) => {}
    }
    for (side, label) in [
        (0usize, "History of old lines"),
        (1, "History of new lines"),
    ] {
        if selection.history[side].is_some() {
            buttons.push(
                theme::button(
                    "selection-history",
                    label,
                    true,
                    action_listener(DiffAction::HistoryOfLines { side }, on_action.clone(), cx),
                )
                .into_any_element(),
            );
        }
    }
    div()
        .id("selection-strip")
        .h(px(STRIP_HEIGHT))
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .pl(px(10.0))
        .pr(px(4.0))
        .rounded(px(STRIP_HEIGHT / 2.0))
        .bg(theme::topbar())
        .border_1()
        .border_color(theme::border())
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme::text())
                .child(selection.chosen.describe()),
        )
        .children(buttons)
        .child(theme::tab_button(
            "selection-close",
            "\u{00d7}",
            action_listener(DiffAction::ClearSelection, on_action, cx),
        ))
}

/// The narrow strip on the right edge of the rows: one mark per hunk at the
/// row it starts on, clickable to jump there.
fn hunk_strip(scrolls: DiffScrolls, hunk_rows: Rc<Vec<usize>>, total_rows: usize) -> Stateful<Div> {
    let bounds = Rc::new(RefCell::new(None::<Bounds<Pixels>>));
    let paint_bounds = bounds.clone();
    let paint_scrolls = scrolls.clone();
    let paint_rows = hunk_rows.clone();
    div()
        .id("hunk-strip")
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(MARK_STRIP_WIDTH))
        .cursor_pointer()
        .on_click(move |event: &ClickEvent, _, _| {
            let ClickEvent::Mouse(click) = event else {
                return;
            };
            let Some(bounds) = *bounds.borrow() else {
                return;
            };
            let y = f32::from(click.up.position.y - bounds.origin.y);
            let marks = hunk_marks(
                &hunk_rows,
                total_rows,
                scrolls.scroll_row() as f32,
                f32::from(bounds.size.height),
                LINE_HEIGHT,
            );
            if let Some(row) = nearest_hunk_row(&hunk_rows, &marks, y) {
                scrolls.scroll_to_row(row);
            }
        })
        .child(canvas(
            move |bounds, _, _| *paint_bounds.borrow_mut() = Some(bounds),
            move |bounds, _, window, _| {
                let marks = hunk_marks(
                    &paint_rows,
                    total_rows,
                    paint_scrolls.scroll_row() as f32,
                    f32::from(bounds.size.height),
                    LINE_HEIGHT,
                );
                for (top, height) in marks {
                    let mark = Bounds::from_corners(
                        point(bounds.origin.x + px(2.0), bounds.origin.y + px(top)),
                        point(
                            bounds.origin.x + px(MARK_STRIP_WIDTH - 2.0),
                            bounds.origin.y + px(top + height),
                        ),
                    );
                    window.paint_quad(fill(mark, theme::accent()));
                }
            },
        ))
}

/// The hunk whose mark is nearest to `y`, for a click on the strip.
fn nearest_hunk_row(hunk_rows: &[usize], marks: &[(f32, f32)], y: f32) -> Option<usize> {
    let nearest = hunk_rows
        .iter()
        .zip(marks)
        .min_by(|(_, one), (_, other)| mark_center(one, y).total_cmp(&mark_center(other, y)))?;
    Some(*nearest.0)
}

/// Distance of the middle of a mark from a click, in strip pixels.
fn mark_center(mark: &(f32, f32), y: f32) -> f32 {
    (mark.0 + mark.1 / 2.0 - y).abs()
}

/// A quiet column for a state without rows, with whatever `notice` says.
pub(crate) fn empty_state(notice: Vec<AnyElement>) -> Div {
    div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .children(notice)
}

/// Something failed: what was said, and the button that asks again — the
/// patch, or the pictures of a binary file.
pub(crate) fn failure_state<V: 'static>(
    failure: &str,
    action: DiffAction,
    on_action: OnAction<V>,
    cx: &Context<V>,
) -> Div {
    empty_state(vec![
        div()
            .max_w(px(420.0))
            .text_size(px(11.0))
            .line_height(px(16.0))
            .text_color(theme::danger())
            .child(failure.to_string())
            .into_any_element(),
        option_button("diff-retry", "Retry", false, action, on_action, cx).into_any_element(),
    ])
}

/// One row of the patch: a hunk header, a unified line, or a split pair. A row
/// that shows a change line takes the press on its gutter that chooses the
/// line, and — while a press is held — reports the rows the pointer moves
/// over, so the selection grows to them.
fn diff_row<V: 'static>(
    row: &DiffRow,
    paint: &Paint,
    index: usize,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> AnyElement {
    if let Some(header) = &row.header {
        return hunk_header_row(header, row.hunk, paint, gutter, cx).into_any_element();
    }
    match &row.right {
        Some(right) => split_row(row, right, paint, index, gutter, cx).into_any_element(),
        None => line_row(row, paint, index, gutter, cx).into_any_element(),
    }
}

/// The change line the cell of `side` at the row shows, as
/// [`DiffView::selectable`] names it, for the renderer to know whether a press
/// on the cell's gutter chooses anything.
fn change_line(row: &DiffRow, side: usize) -> Option<usize> {
    let cell = row
        .right
        .as_ref()
        .filter(|_| side == 1)
        .unwrap_or(&row.left);
    let change = match side {
        1 => matches!(cell.kind, DiffCellKind::Added | DiffCellKind::Modified),
        _ => matches!(
            cell.kind,
            DiffCellKind::Added | DiffCellKind::Deleted | DiffCellKind::Modified
        ),
    };
    change.then_some(row.lines[side]).flatten()
}

/// The `@@ … @@` line between hunks, set off on the panel color, with the
/// buttons that act on the hunk below it when the comparison allows anything.
fn hunk_header_row<V: 'static>(
    header: &str,
    hunk: usize,
    paint: &Paint,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> Div {
    let on_action = gutter.on_action.clone();
    let mut buttons: Vec<AnyElement> = Vec::new();
    let live = paint.selection.ops.is_ok();
    if let Ok(ops) = &paint.selection.ops {
        if ops.stage {
            buttons.push(
                hunk_button(
                    ("hunk-stage", hunk),
                    "Stage hunk",
                    DiffAction::StageHunk(hunk),
                    gutter,
                    cx,
                )
                .into_any_element(),
            );
        }
        if ops.unstage {
            buttons.push(
                hunk_button(
                    ("hunk-unstage", hunk),
                    "Unstage hunk",
                    DiffAction::UnstageHunk(hunk),
                    gutter,
                    cx,
                )
                .into_any_element(),
            );
        }
        if ops.discard {
            buttons.push(
                hunk_button(
                    ("hunk-discard", hunk),
                    "Discard\u{2026}",
                    DiffAction::DiscardHunk(hunk),
                    gutter,
                    cx,
                )
                .into_any_element(),
            );
        }
    }
    div()
        .h(px(LINE_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .bg(theme::surface())
        .pl(px(12.0))
        .pr(px(6.0))
        .child(
            div()
                .id(("hunk-select", hunk))
                .min_w(px(0.0))
                .truncate()
                .font_family(MONO.to_string())
                .text_size(px(FONT_SIZE - 1.0))
                .text_color(theme::text_faint())
                .when(live, |text| {
                    text.cursor_pointer()
                        .hover(|text| text.text_color(theme::text_muted()))
                        .on_click(action_listener(
                            DiffAction::SelectHunk(hunk),
                            on_action.clone(),
                            cx,
                        ))
                })
                .child(header.to_string()),
        )
        .children(buttons)
}

/// A small button of a hunk header: a label in the UI font, 16px high so it
/// fits the row, bordered and muted until hovered.
fn hunk_button<V: 'static>(
    id: (&'static str, usize),
    label: &'static str,
    action: DiffAction,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .ml(px(6.0))
        .h(px(16.0))
        .px(px(5.0))
        .flex()
        .items_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(theme::border())
        .bg(theme::topbar())
        .text_size(px(10.0))
        .line_height(px(12.0))
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|button| button.bg(theme::hover()).text_color(theme::text()))
        .on_click(action_listener(action, gutter.on_action.clone(), cx))
        .child(label)
}

/// The listener of a gutter that chooses a line: the press chooses, toggles
/// or grows the selection, and remembers the row until the release so the
/// rows the pointer crosses meanwhile grow the selection to them.
fn press<V: 'static>(
    row: usize,
    side: usize,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let pressed = gutter.drag.clone();
    let on_action = gutter.on_action.clone();
    cx.listener(move |view, event: &MouseDownEvent, window, cx| {
        let (extend, toggle) = line_click(event);
        pressed.set(Some((row, side)));
        on_action(
            view,
            DiffAction::SelectLine {
                row,
                side,
                extend,
                toggle,
            },
            window,
            cx,
        )
    })
}

/// The listener of a row that grows the selection to it while a press that
/// chose a line is held and the pointer crosses the row.
fn drag_over<V: 'static>(
    row: usize,
    side: usize,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static {
    let held = gutter.drag.clone();
    let on_action = gutter.on_action.clone();
    cx.listener(move |view, event: &MouseMoveEvent, window, cx| {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if held.get().is_some_and(|(anchor, _)| anchor != row) {
            on_action(view, DiffAction::ExtendLine { row, side }, window, cx);
        }
    })
}

/// Whether the cell of `side` shows a line a press on its gutter may choose:
/// a change line, in a comparison something can be done with lines.
fn selectable(paint: &Paint, row: &DiffRow, side: usize) -> bool {
    paint.selection.ops.is_ok() && change_line(row, side).is_some()
}

/// Whether the cell of `side` shows one of the chosen lines.
fn chosen(paint: &Paint, row: &DiffRow, side: usize) -> bool {
    change_line(row, side).is_some_and(|line| paint.selection.chosen.contains(row.hunk, line))
}

/// A unified row: both line numbers, the marker and the line, with its change
/// color on the left edge and the background — never color alone. A change
/// line's gutter takes the press that chooses it, and the row reports the
/// pointer crossing it while such a press is held.
fn line_row<V: 'static>(
    row: &DiffRow,
    paint: &Paint,
    index: usize,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let cell = &row.left;
    let selectable = selectable(paint, row, 0);
    let chosen = chosen(paint, row, 0);
    div()
        .id(("diff-row", index))
        .h(px(LINE_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .border_l_2()
        .when(
            !cell.continuation && cell.kind != DiffCellKind::Context,
            |row| {
                row.bg(cell_color(cell.kind).opacity(0.12))
                    .border_color(cell_color(cell.kind))
            },
        )
        .when(chosen, |row| {
            row.bg(theme::selection().opacity(0.45))
                .border_color(theme::accent())
        })
        .child(
            number_cell(
                ("diff-number", index * 2),
                cell.numbers.first().copied().flatten(),
                paint.number_width,
                chosen,
            )
            .when(selectable, |number| {
                number
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, press(index, 0, gutter, cx))
            }),
        )
        .when(selectable, |row| {
            row.on_mouse_move(drag_over(index, 0, gutter, cx))
        })
        .child(number_cell(
            ("diff-number", index * 2 + 1),
            cell.numbers.get(1).copied().flatten(),
            paint.number_width,
            false,
        ))
        .child(marker_cell(cell))
        .child(text_cell(cell, paint, index, 0))
}

/// A side-by-side row: the old side and the new one, with a hairline between.
fn split_row<V: 'static>(
    row: &DiffRow,
    right: &DiffCell,
    paint: &Paint,
    index: usize,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> Div {
    div()
        .h(px(LINE_HEIGHT))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .child(half(row, &row.left, paint, index, 0, gutter, cx))
        .child(div().flex_none().w(px(1.0)).h_full().bg(theme::border()))
        .child(half(row, right, paint, index, 1, gutter, cx))
}

/// One side of a split row, sized to exactly half the row so the two sides
/// always line up. `side` is `0` for the old one and `1` for the new one; the
/// gutter of a change line chooses it.
fn half<V: 'static>(
    row: &DiffRow,
    cell: &DiffCell,
    paint: &Paint,
    index: usize,
    side: usize,
    gutter: &Gutter<V>,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let selectable = selectable(paint, row, side);
    let chosen = chosen(paint, row, side);
    let numbers = cell.numbers.first().copied().flatten();
    let width = paint.number_width;
    div()
        .id(("diff-half", index * 2 + side))
        .h_full()
        .flex_grow(1.0)
        .flex_basis(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .border_l_2()
        .when(cell.kind == DiffCellKind::Empty, |side| {
            side.bg(theme::border().opacity(0.35))
        })
        .when(
            cell.kind != DiffCellKind::Empty && cell.kind != DiffCellKind::Context,
            |side| {
                side.bg(cell_color(cell.kind).opacity(0.12))
                    .border_color(cell_color(cell.kind))
            },
        )
        .when(chosen, |side| {
            side.bg(theme::selection().opacity(0.45))
                .border_color(theme::accent())
        })
        .child(number_cell(
            ("diff-number", index * 2 + side),
            numbers,
            width,
            chosen,
        ))
        .when(selectable, |half| {
            half.on_mouse_down(MouseButton::Left, press(index, side, gutter, cx))
                .on_mouse_move(drag_over(index, side, gutter, cx))
        })
        .child(marker_cell(cell))
        .child(text_cell(cell, paint, index, side))
}

/// A line-number cell: the right-aligned digits of one side, or blank; filled
/// with the selection color while its line is chosen.
fn number_cell(
    id: (&'static str, usize),
    number: Option<u32>,
    width: f32,
    chosen: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .w(px(width))
        .h_full()
        .px(px(NUMBER_PADDING))
        .flex()
        .items_center()
        .justify_end()
        .font_family(MONO.to_string())
        .text_size(px(FONT_SIZE - 1.0))
        .when(chosen, |cell| {
            cell.bg(theme::selection()).text_color(theme::text())
        })
        .when(!chosen, |cell| cell.text_color(theme::text_faint()))
        .child(number.map_or(String::new(), |number| number.to_string()))
}

/// The `+`/`-` marker of a row, never the only signal of a change.
fn marker_cell(cell: &DiffCell) -> Div {
    let marker = match cell.kind {
        DiffCellKind::Added | DiffCellKind::Modified => "+",
        DiffCellKind::Deleted => "\u{2212}",
        DiffCellKind::Empty | DiffCellKind::Context => "",
    };
    div()
        .flex_none()
        .w(px(MARKER_WIDTH))
        .flex()
        .items_center()
        .justify_center()
        .font_family(MONO.to_string())
        .text_size(px(FONT_SIZE))
        .text_color(cell_color(cell.kind))
        .child(marker)
}

/// The text of a cell, cut into runs at the edges of the inline highlights,
/// the syntax spans and the find matches, so a span can carry its own colors.
/// A side that ends without a newline is closed by the muted hint its `Paint`
/// points at. `side` is `0` for a row's left/old cell and `1` for its
/// right/new one; a unified row's cell is its left side.
fn text_cell(cell: &DiffCell, paint: &Paint, index: usize, side: usize) -> Div {
    let text = if paint.show_whitespace {
        visible_whitespace(&cell.text).into_owned()
    } else {
        cell.text.clone()
    };
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .pr(px(TEXT_PADDING))
        .children(
            text_runs(
                &text,
                &cell.inline,
                &cell.spans,
                &cell_matches(&paint.find, index, &cell.text),
            )
            .into_iter()
            .filter_map(|run| {
                text.get(run.start..run.end).map(|piece| {
                    div()
                        .flex_none()
                        .text_color(run_color(&run))
                        .when_some(run.background(), |span, background| span.bg(background))
                        .child(piece.to_string())
                })
            }),
        )
        .when(
            !cell.continuation && paint.newline.covers(index, side),
            |text| text.child(newline_hint()),
        )
}

/// The muted word a side without a trailing newline ends with.
fn newline_hint() -> Div {
    div()
        .flex_none()
        .ml(px(8.0))
        .text_size(px(FONT_SIZE - 1.0))
        .text_color(theme::text_faint())
        .child(NO_NEWLINE)
}

/// Color of a run of text: a syntax scope colours it where one covers the
/// run, changed words read as the accent where none does, and everything else
/// keeps the text color, a find match included. The backgrounds of the inline
/// highlight and the find match are the run's own, and stay.
fn run_color(run: &Run) -> Hsla {
    if let Some(scope) = run.scope {
        theme::syntax(scope)
    } else if run.inline && !run.find {
        theme::accent()
    } else {
        theme::text()
    }
}

/// Color of the change marker and background of a cell: green for what came
/// in, red for what went, nothing for the rest.
fn cell_color(kind: DiffCellKind) -> Hsla {
    match kind {
        DiffCellKind::Added | DiffCellKind::Modified => theme::success(),
        DiffCellKind::Deleted => theme::danger(),
        DiffCellKind::Empty | DiffCellKind::Context => theme::text(),
    }
}

/// One span of a line as it is drawn: the byte range, whether the inline
/// highlight covers it, whether a find match does — the find color wins where
/// both do — and the syntax scope the run draws in, when one covers it.
/// Neighbours that draw alike are merged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Run {
    start: usize,
    end: usize,
    inline: bool,
    find: bool,
    current: bool,
    /// Scope the syntax colouring gives the run; runs never cross a span
    /// edge, so the first byte decides.
    scope: Option<Scope>,
}

impl Run {
    /// Background the span paints behind its text, if any.
    fn background(self) -> Option<Hsla> {
        if self.find {
            return Some(if self.current {
                theme::warning().opacity(0.8)
            } else {
                theme::warning().opacity(0.35)
            });
        }
        self.inline.then(|| theme::accent().opacity(0.22))
    }
}

/// Cuts `text` into runs at the edges of every highlight range and every
/// syntax span, clamped to character boundaries, so a wide character is never
/// split in two.
fn text_runs(
    text: &str,
    inline: &[(usize, usize)],
    spans: &[Span],
    find: &[(usize, usize, bool)],
) -> Vec<Run> {
    let inline: Vec<(usize, usize)> = inline
        .iter()
        .filter_map(|&(start, end)| span_range(text, start, end))
        .collect();
    let find: Vec<(usize, usize, bool)> = find
        .iter()
        .filter_map(|&(start, end, current)| {
            span_range(text, start, end).map(|(start, end)| (start, end, current))
        })
        .collect();
    let spans: Vec<(usize, usize, Scope)> = spans
        .iter()
        .filter_map(|span| {
            span_range(text, span.start, span.end).map(|(start, end)| (start, end, span.scope))
        })
        .collect();
    let mut edges = vec![0, text.len()];
    edges.extend(inline.iter().flat_map(|&(start, end)| [start, end]));
    edges.extend(spans.iter().flat_map(|&(start, end, _)| [start, end]));
    edges.extend(find.iter().flat_map(|&(start, end, _)| [start, end]));
    edges.sort_unstable();
    edges.dedup();
    edges
        .windows(2)
        .map(|edge| {
            let (start, end) = (edge[0], edge[1]);
            let middle = start + (end - start) / 2;
            let hit = find
                .iter()
                .find(|&&(from, to, _)| from <= middle && middle < to);
            Run {
                start,
                end,
                inline: inline
                    .iter()
                    .any(|&(from, to)| from <= middle && middle < to),
                find: hit.is_some(),
                current: hit.is_some_and(|&(_, _, current)| current),
                scope: spans
                    .iter()
                    .find(|&&(from, to, _)| from <= start && start < to)
                    .map(|&(_, _, scope)| scope),
            }
        })
        .fold(Vec::new(), |mut runs, run| {
            let alike = runs.last().is_some_and(|last| {
                last.end == run.start
                    && last.inline == run.inline
                    && last.find == run.find
                    && last.current == run.current
                    && last.scope == run.scope
            });
            if alike {
                let last = runs.last_mut().expect("checked above");
                last.end = run.end;
            } else {
                runs.push(run);
            }
            runs
        })
}

/// The part of `text` a highlight covers, pulled onto character boundaries: a
/// range that starts inside a character starts at its first byte, and one that
/// ends inside it ends after it. `None` when nothing is left.
fn span_range(text: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let start = start.clamp(0, text.len());
    let end = end.clamp(0, text.len());
    if start >= end {
        return None;
    }
    let start = (start..text.len()).find(|at| text.is_char_boundary(*at))?;
    let end = (start..=end).rev().find(|at| text.is_char_boundary(*at))?;
    (start < end).then_some((start, end))
}

/// The find matches that land in this cell: a match belongs to the cell whose
/// text carries the query at its range, so the matches of the other side of a
/// split row do not light this one up. `(start, end, current)`.
fn cell_matches(find: &FindState, row: usize, text: &str) -> Vec<(usize, usize, bool)> {
    if find.matches.is_empty() || find.query.is_empty() {
        return Vec::new();
    }
    let needle = find.query.to_lowercase();
    find.matches
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, (at, _, _))| at == row)
        .filter(|&(_, (_, start, end))| {
            text.get(start..end)
                .is_some_and(|piece| piece.to_lowercase() == needle)
        })
        .map(|(index, (_, start, end))| (start, end, find.current == Some(index)))
        .collect()
}

/// The cells of a row that count toward the +/− tally: a unified row by its
/// kind, a split row by its side (the left one is the old line, the right one
/// the new). A continuation carries no line of its own.
fn change_counts(rows: &[DiffRow]) -> (usize, usize) {
    let mut added = 0;
    let mut deleted = 0;
    for row in rows {
        let split = row.right.is_some();
        for (side, cell) in [Some(&row.left), row.right.as_ref()]
            .into_iter()
            .enumerate()
        {
            let Some(cell) = cell else {
                continue;
            };
            if cell.continuation || matches!(cell.kind, DiffCellKind::Empty | DiffCellKind::Context)
            {
                continue;
            }
            let is_added = if split {
                side == 1
            } else {
                cell.kind != DiffCellKind::Deleted
            };
            if is_added {
                added += 1;
            } else {
                deleted += 1;
            }
        }
    }
    (added, deleted)
}

/// Widest line number of the patch, so every number cell is the same width.
fn number_digits(rows: &[DiffRow]) -> u32 {
    rows.iter()
        .filter_map(|row| {
            row.left
                .numbers
                .into_iter()
                .chain(row.right.iter().flat_map(|cell| cell.numbers))
                .flatten()
                .max()
        })
        .max()
        .unwrap_or(0)
}

/// Digits a number needs, and so the width a number column keeps.
fn digits_of(mut number: u32) -> usize {
    let mut digits = 1;
    while number >= 10 {
        number /= 10;
        digits += 1;
    }
    digits
}

/// Bytes a row carries, for the measurement cache of `DiffScrolls`.
fn row_bytes(row: &DiffRow) -> usize {
    let header = row.header.as_ref().map_or(0, String::len);
    let right = row.right.as_ref().map_or(0, |cell| cell.text.len());
    header + row.left.text.len() + right
}

/// Width the column draws at when lines run free: the gutters and markers of
/// the layout plus the widest line, so horizontal scrolling reaches every
/// column of every row.
fn content_width(layout: DiffLayout, number_width: f32, columns: usize, char_width: f32) -> f32 {
    let text = columns as f32 * char_width;
    match layout {
        DiffLayout::Unified => number_width * 2.0 + MARKER_WIDTH + text + TEXT_PADDING,
        DiffLayout::SideBySide => (number_width + MARKER_WIDTH + text + TEXT_PADDING) * 2.0,
    }
}

/// Advance of one character of the row font: `M` shapes to the width every
/// column of the monospace grid shares.
fn char_width(window: &Window) -> f32 {
    let run = TextRun {
        len: 1,
        font: font(MONO),
        ..Default::default()
    };
    let shaped = window
        .text_system()
        .shape_line("M".into(), px(FONT_SIZE), &[run], None);
    f32::from(shaped.width).max(1.0)
}

/// Columns a character occupies: two for the full-width scripts.
fn is_wide(character: char) -> bool {
    matches!(
        character as u32,
        0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x3FFFD
    )
}

/// The path the header names: the old path ahead of it when a rename moved it.
fn path_text(entry: &FileEntry) -> String {
    match &entry.old_path {
        Some(old) => format!("{} → {}", old.as_str(), entry.path.as_str()),
        None => entry.path.as_str().to_string(),
    }
}

/// A mode change the way Git prints it: octal, without the `0o`.
fn mode_text((old, new): (u32, u32)) -> String {
    format!("{old:o} → {new:o}")
}

/// `Renamed 92%` for a rename below full similarity; `None` at 100%, where the
/// path text already names the file it came from.
fn renamed_text(similarity: Option<u8>) -> Option<String> {
    let similarity = similarity?;
    (similarity < 100).then(|| format!("Renamed {similarity}%"))
}

/// The sizes of the two ends as the header reads them, or nothing when the
/// patch carries none: `120 B → 96 B` for a change, `120 B` when one end only.
pub(crate) fn sizes_text(sizes: (Option<u64>, Option<u64>)) -> Option<String> {
    let (base, target) = sizes;
    let base = base.map(format_size);
    let target = target.map(format_size);
    match (&base, &target) {
        (None, None) => None,
        _ => Some(match (base, target) {
            (Some(base), Some(target)) => format!("{base} → {target}"),
            (Some(base), None) => base,
            (None, Some(target)) => target,
            (None, None) => unreachable!("handled above"),
        }),
    }
}

/// A byte count the way a file manager writes it: small counts in bytes,
/// larger ones in KB and MB.
pub(crate) fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let (unit, scale) = if bytes < 1024 * 1024 {
        ("KB", 1024.0)
    } else {
        ("MB", 1024.0 * 1024.0)
    };
    format!("{:.1} {unit}", bytes as f32 / scale)
}

/// What the header says when the patch was cut off at the size limit.
fn truncated_text() -> String {
    format!(
        "Truncated at {:.0} MiB",
        MAX_PATCH_BYTES as f32 / (1024.0 * 1024.0)
    )
}

/// Label of the context button: the lines of context, or the whole file.
fn context_label(context: PatchContext) -> String {
    match context {
        PatchContext::Lines(lines) => format!("Context: {lines}"),
        PatchContext::WholeFile => "Context: All".to_string(),
    }
}

/// "2 / 7" for the current find match, or nothing when find is idle.
fn match_position(find: &FindState) -> Option<String> {
    let current = find.current?;
    Some(format!("{} / {}", current + 1, find.matches.len()))
}

/// One side of the +/− tally of the header.
fn count_text(text: String, color: Hsla) -> Div {
    div()
        .flex_none()
        .font_family(MONO.to_string())
        .text_size(px(11.0))
        .text_color(color)
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn cell(text: &str, inline: &[(usize, usize)]) -> DiffCell {
        DiffCell {
            numbers: [None, None],
            kind: DiffCellKind::Context,
            text: text.to_string(),
            inline: inline.to_vec(),
            spans: Vec::new(),
            continuation: false,
        }
    }

    /// A syntax span, which the assertions of the colours read better with.
    fn span(start: usize, end: usize, scope: Scope) -> Span {
        Span { start, end, scope }
    }

    /// One row of the patch, for the tests of where hints and marks land.
    fn row(left: DiffCell, right: Option<DiffCell>) -> DiffRow {
        DiffRow {
            hunk: 0,
            header: None,
            lines: [None, None],
            left,
            right,
        }
    }

    fn find_state(matches: &[(usize, usize, usize)], current: Option<usize>) -> FindState {
        FindState {
            query: "aa".to_string(),
            matches: matches.to_vec(),
            current,
        }
    }

    #[test]
    fn a_strip_without_two_hunks_draws_nothing() {
        assert!(hunk_marks(&[], 100, 0.0, 800.0, 20.0).is_empty());
        assert!(hunk_marks(&[40], 100, 0.0, 800.0, 20.0).is_empty());
    }

    #[test]
    fn an_empty_view_draws_no_marks() {
        assert!(hunk_marks(&[0, 1], 0, 0.0, 300.0, 20.0).is_empty());
    }

    #[test]
    fn marks_sit_where_their_hunk_is_on_screen() {
        let marks = hunk_marks(&[10, 40], 100, 0.0, 900.0, 20.0);
        assert_eq!(marks, [(200.0, 600.0), (800.0, 100.0)]);
    }

    #[test]
    fn marks_scale_with_the_row_height() {
        let single = hunk_marks(&[10, 40], 100, 0.0, 1800.0, 20.0);
        let double = hunk_marks(&[10, 40], 100, 0.0, 1800.0, 40.0);
        assert_eq!(double[0].0, single[0].0 * 2.0);
    }

    #[test]
    fn marks_follow_the_scroll_and_clamp_at_the_edges() {
        let scrolled = hunk_marks(&[10, 40], 100, 5.0, 900.0, 20.0);
        assert_eq!(scrolled[0].0, 100.0);

        let above = hunk_marks(&[10, 40], 100, 50.0, 900.0, 20.0);
        assert_eq!(above[0].0, 0.0);

        let below = hunk_marks(&[10, 40], 100, 0.0, 300.0, 20.0);
        assert_eq!(below[1].0, 297.0);
        assert!(
            below
                .iter()
                .all(|&(top, height)| top >= 0.0 && top + height <= 300.0)
        );
    }

    #[test]
    fn marks_stay_inside_the_viewport_wherever_the_scroll_sits() {
        for scroll in [0.0, 25.0, 60.0, 120.0] {
            for viewport in [300.0, 900.0] {
                for (top, height) in hunk_marks(&[10, 40, 80], 100, scroll, viewport, 20.0) {
                    assert!(top >= 0.0 && top + height <= viewport);
                }
            }
        }
    }

    #[test]
    fn a_mark_keeps_its_hunk_even_when_the_row_runs_past_the_end() {
        let marks = hunk_marks(&[10, 200], 100, 0.0, 900.0, 20.0);
        assert_eq!(marks.len(), 2);
    }

    #[test]
    fn a_click_jumps_to_the_mark_it_lands_on() {
        let rows = [10, 40];
        let marks = hunk_marks(&rows, 100, 0.0, 900.0, 20.0);
        assert_eq!(nearest_hunk_row(&rows, &marks, 210.0), Some(10));
        assert_eq!(nearest_hunk_row(&rows, &marks, 850.0), Some(40));
        assert_eq!(nearest_hunk_row(&[], &[], 5.0), None);
    }

    #[test]
    fn line_columns_counts_one_per_character_and_two_per_wide_one() {
        assert_eq!(line_columns(""), 0);
        assert_eq!(line_columns("let x = 1;"), 10);
        assert_eq!(line_columns("中文"), 4);
        assert_eq!(line_columns("let x = 中文;"), 13);
        assert_eq!(line_columns("é"), 1);
    }

    #[test]
    fn visible_whitespace_draws_every_space() {
        assert_eq!(
            visible_whitespace("  a b  ").as_ref(),
            "\u{b7}\u{b7}a\u{b7}b\u{b7}\u{b7}"
        );
        assert_eq!(visible_whitespace("a\tb").as_ref(), "a\tb");
        assert_eq!(visible_whitespace("中文").as_ref(), "中文");
        assert_eq!(visible_whitespace("").as_ref(), "");
    }

    #[test]
    fn visible_whitespace_borrows_a_line_without_spaces() {
        assert!(matches!(visible_whitespace("plain"), Cow::Borrowed(_)));
        assert!(matches!(visible_whitespace("a b"), Cow::Owned(_)));
    }

    #[test]
    fn a_plain_line_is_one_run() {
        let runs = text_runs("let x = 1;", &[], &[], &[]);
        assert_eq!(
            runs,
            [Run {
                start: 0,
                end: 10,
                inline: false,
                find: false,
                current: false,
                scope: None
            }]
        );
    }

    #[test]
    fn runs_are_cut_at_the_edges_of_the_highlights() {
        let runs = text_runs("let x = 1;", &[(4, 5)], &[], &[]);
        assert_eq!(
            runs.iter()
                .map(|run| (run.start, run.end, run.inline))
                .collect::<Vec<_>>(),
            [(0, 4, false), (4, 5, true), (5, 10, false)]
        );
    }

    #[test]
    fn the_find_color_wins_where_it_overlaps_the_inline_one() {
        let runs = text_runs("abcd", &[(0, 4)], &[], &[(1, 3, true)]);
        assert_eq!(
            runs.iter()
                .map(|run| (run.start, run.end, run.inline, run.find, run.current))
                .collect::<Vec<_>>(),
            [
                (0, 1, true, false, false),
                (1, 3, true, true, true),
                (3, 4, true, false, false)
            ]
        );
    }

    #[test]
    fn runs_never_split_a_wide_character() {
        // The range ends one byte into 中, which is three bytes long.
        let runs = text_runs("中文x", &[(0, 4)], &[], &[]);
        assert_eq!(
            runs.iter()
                .map(|run| (run.start, run.end, run.inline))
                .collect::<Vec<_>>(),
            [(0, 3, true), (3, 7, false)]
        );
        // A range that starts inside a character has nothing left to cover.
        let runs = text_runs("中文x", &[(1, 4)], &[], &[]);
        assert_eq!(
            runs.iter()
                .map(|run| (run.start, run.end, run.inline))
                .collect::<Vec<_>>(),
            [(0, 7, false)]
        );
    }

    #[test]
    fn neighbours_that_highlight_alike_merge_back() {
        let runs = text_runs("abcd", &[(0, 1), (1, 2)], &[], &[]);
        assert_eq!(
            runs.iter()
                .map(|run| (run.start, run.end, run.inline))
                .collect::<Vec<_>>(),
            [(0, 2, true), (2, 4, false)]
        );
    }

    #[test]
    fn runs_are_cut_at_the_edges_of_the_syntax_spans() {
        let spans = [span(0, 3, Scope::Keyword), span(8, 9, Scope::Number)];
        let runs = text_runs("let x = 1;", &[], &spans, &[]);
        assert_eq!(
            runs.iter()
                .map(|run| (run.start, run.end, run.scope))
                .collect::<Vec<_>>(),
            [
                (0, 3, Some(Scope::Keyword)),
                (3, 8, None),
                (8, 9, Some(Scope::Number)),
                (9, 10, None)
            ]
        );
    }

    #[test]
    fn a_run_inside_a_keyword_span_takes_the_keyword_color() {
        let spans = [span(0, 3, Scope::Keyword)];
        let runs = text_runs("let x = 1;", &[], &spans, &[]);
        assert_eq!(run_color(&runs[0]), theme::syntax(Scope::Keyword));
        assert_eq!(
            run_color(&runs[1]),
            theme::text(),
            "a run outside any span keeps the text color"
        );
    }

    #[test]
    fn an_inline_run_keeps_its_accent_where_no_span_covers_it() {
        let runs = text_runs("abcd", &[(0, 4)], &[], &[]);
        assert_eq!(run_color(&runs[0]), theme::accent());
        // Where a span covers the run, only the text color comes from it.
        let spans = [span(0, 4, Scope::Function)];
        let runs = text_runs("abcd", &[(0, 4)], &spans, &[]);
        assert_eq!(run_color(&runs[0]), theme::syntax(Scope::Function));
        assert_eq!(runs[0].background(), Some(theme::accent().opacity(0.22)));
    }

    #[test]
    fn a_mode_change_reads_the_way_git_prints_it() {
        assert_eq!(mode_text((0o100644, 0o100755)), "100644 → 100755");
    }

    #[test]
    fn a_rename_below_full_similarity_says_how_similar() {
        assert_eq!(renamed_text(Some(92)), Some("Renamed 92%".to_string()));
        assert_eq!(
            renamed_text(Some(100)),
            None,
            "the path text already names the file it came from"
        );
        assert_eq!(renamed_text(None), None);
    }

    #[test]
    fn the_no_newline_hint_ends_the_last_line_of_its_side() {
        let mut deleted = cell("old", &[]);
        deleted.kind = DiffCellKind::Deleted;
        let mut added = cell("new", &[]);
        added.kind = DiffCellKind::Added;
        let rows = [row(deleted.clone(), None), row(added.clone(), None)];
        assert_eq!(
            newline_mark(
                &rows,
                NoNewline {
                    old: true,
                    new: true
                },
                DiffLayout::Unified
            ),
            NewlineMarks {
                old: Some((0, 0)),
                new: Some((1, 0))
            }
        );

        // A hunk header is never the last line, and a side without the marker
        // gets no hint.
        let mut header = row(cell("@@ -1 +1 @@", &[]), None);
        header.header = Some("@@ -1 +1 @@".to_string());
        let rows = [header, row(deleted, None)];
        assert_eq!(
            newline_mark(
                &rows,
                NoNewline {
                    old: true,
                    new: false
                },
                DiffLayout::Unified
            ),
            NewlineMarks {
                old: Some((1, 0)),
                new: None
            }
        );
    }

    #[test]
    fn the_no_newline_hint_ends_the_side_that_carries_a_line() {
        let mut left = cell("old", &[]);
        left.kind = DiffCellKind::Modified;
        let mut empty = cell("", &[]);
        empty.kind = DiffCellKind::Empty;
        let mut right = cell("new", &[]);
        right.kind = DiffCellKind::Modified;
        let rows = [
            row(left.clone(), Some(empty.clone())),
            row(empty, Some(right)),
        ];
        assert_eq!(
            newline_mark(
                &rows,
                NoNewline {
                    old: true,
                    new: true
                },
                DiffLayout::SideBySide
            ),
            NewlineMarks {
                old: Some((0, 0)),
                new: Some((1, 1))
            }
        );
        // Without a marker on a side, that side is left alone.
        assert_eq!(
            newline_mark(
                &rows,
                NoNewline {
                    old: false,
                    new: true
                },
                DiffLayout::SideBySide
            ),
            NewlineMarks {
                old: None,
                new: Some((1, 1))
            }
        );
    }

    #[test]
    fn the_no_newline_hint_lands_on_the_first_piece_of_a_wrapped_line() {
        let mut deleted = cell("old", &[]);
        deleted.kind = DiffCellKind::Deleted;
        let mut continuation = deleted.clone();
        continuation.continuation = true;
        let rows = [row(deleted, None), row(continuation, None)];
        assert_eq!(
            newline_mark(
                &rows,
                NoNewline {
                    old: true,
                    new: false
                },
                DiffLayout::Unified
            ),
            NewlineMarks {
                old: Some((0, 0)),
                new: None
            },
            "a continuation is not the cell the line starts in"
        );
    }

    #[test]
    fn a_match_belongs_to_the_cell_that_carries_the_query() {
        let find = find_state(&[(3, 0, 2), (3, 2, 4)], Some(1));
        assert_eq!(
            cell_matches(&find, 3, "aaaa"),
            [(0, 2, false), (2, 4, true)]
        );
        assert!(cell_matches(&find, 3, "bbbb").is_empty());
        assert!(cell_matches(&find, 4, "aaaa").is_empty());
    }

    #[test]
    fn an_idle_find_highlights_nothing() {
        assert!(cell_matches(&find_state(&[], None), 0, "aaaa").is_empty());
    }

    #[test]
    fn sizes_read_like_a_file_manager_says_them() {
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(1_200), "1.2 KB");
        assert_eq!(format_size(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn the_sizes_of_both_sides_join_with_an_arrow() {
        assert_eq!(
            sizes_text((Some(120), Some(96))),
            Some("120 B → 96 B".to_string())
        );
        assert_eq!(sizes_text((Some(120), None)), Some("120 B".to_string()));
        assert_eq!(sizes_text((None, Some(96))), Some("96 B".to_string()));
        assert_eq!(sizes_text((None, None)), None);
    }

    #[test]
    fn the_context_button_names_its_value() {
        assert_eq!(context_label(PatchContext::Lines(1)), "Context: 1");
        assert_eq!(context_label(PatchContext::WholeFile), "Context: All");
    }

    #[test]
    fn digits_of_counts_the_number_columns_width() {
        assert_eq!(digits_of(0), 1);
        assert_eq!(digits_of(9), 1);
        assert_eq!(digits_of(99), 2);
        assert_eq!(digits_of(4_096), 4);
    }

    #[test]
    fn the_position_names_the_current_match() {
        assert_eq!(
            match_position(&find_state(&[(0, 0, 2), (1, 4, 6)], Some(1))),
            Some("2 / 2".to_string())
        );
        assert_eq!(match_position(&find_state(&[], None)), None);
    }

    #[test]
    fn the_counts_say_what_the_patch_adds_and_deletes() {
        let mut added = cell("+one", &[]);
        added.kind = DiffCellKind::Added;
        let mut deleted = cell("-one", &[]);
        deleted.kind = DiffCellKind::Deleted;
        let mut carried = deleted.clone();
        carried.continuation = true;
        let mut modified = cell("one", &[]);
        modified.kind = DiffCellKind::Modified;
        let unified = DiffRow {
            hunk: 0,
            header: None,
            lines: [Some(0), None],
            left: added.clone(),
            right: None,
        };
        let continued = DiffRow {
            hunk: 0,
            header: None,
            lines: [Some(0), None],
            left: carried,
            right: None,
        };
        let paired = DiffRow {
            hunk: 0,
            header: None,
            lines: [Some(0), Some(1)],
            left: modified.clone(),
            right: Some(modified),
        };
        assert_eq!(change_counts(&[unified]), (1, 0));
        assert_eq!(change_counts(&[continued]), (0, 0));
        assert_eq!(change_counts(&[paired]), (1, 1));
    }

    #[test]
    fn the_width_fits_the_gutters_and_the_widest_line() {
        let unified = content_width(DiffLayout::Unified, 40.0, 10, 8.0);
        assert_eq!(unified, 40.0 * 2.0 + MARKER_WIDTH + 80.0 + TEXT_PADDING);
        let split = content_width(DiffLayout::SideBySide, 40.0, 10, 8.0);
        assert_eq!(split, (40.0 + MARKER_WIDTH + 80.0 + TEXT_PADDING) * 2.0);
    }

    /// A press on a gutter, with the modifiers held.
    fn press(modifiers: Modifiers) -> MouseDownEvent {
        MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(0.0), px(0.0)),
            modifiers,
            click_count: 1,
            first_mouse: false,
        }
    }

    #[test]
    fn a_press_names_its_line_by_side_and_change() {
        let mut added = cell("+one", &[]);
        added.kind = DiffCellKind::Added;
        let mut deleted = cell("-one", &[]);
        deleted.kind = DiffCellKind::Deleted;
        let mut modified = cell("one", &[]);
        modified.kind = DiffCellKind::Modified;
        // A unified addition keeps its line in the left cell.
        let unified = DiffRow {
            hunk: 0,
            header: None,
            lines: [Some(3), None],
            left: added.clone(),
            right: None,
        };
        assert_eq!(change_line(&unified, 0), Some(3));
        assert_eq!(change_line(&unified, 1), None, "no right line in unified");
        // Split: a deletion is on the left only, an addition on the right only,
        // a modification on both.
        let split = DiffRow {
            hunk: 0,
            header: None,
            lines: [Some(1), Some(2)],
            left: deleted.clone(),
            right: Some(added.clone()),
        };
        assert_eq!(change_line(&split, 0), Some(1));
        assert_eq!(change_line(&split, 1), Some(2));
        let pair = DiffRow {
            hunk: 0,
            header: None,
            lines: [Some(1), Some(2)],
            left: modified.clone(),
            right: Some(modified),
        };
        assert_eq!(change_line(&pair, 0), Some(1));
        assert_eq!(change_line(&pair, 1), Some(2));
        // A deletion on the right names nothing, nor does a context line.
        let wrong_side = DiffRow {
            hunk: 0,
            header: None,
            lines: [None, Some(2)],
            left: cell("one", &[]),
            right: Some(deleted),
        };
        assert_eq!(change_line(&wrong_side, 1), None);
        assert_eq!(change_line(&wrong_side, 0), None);
        assert_eq!(change_line(&unified_with_context(), 0), None);
    }

    fn unified_with_context() -> DiffRow {
        DiffRow {
            hunk: 0,
            header: None,
            lines: [Some(0), None],
            left: cell(" one", &[]),
            right: None,
        }
    }

    #[test]
    fn shift_extends_and_the_platform_modifier_toggles() {
        assert_eq!(line_click(&press(Modifiers::default())), (false, false));
        assert_eq!(
            line_click(&press(Modifiers {
                shift: true,
                ..Default::default()
            })),
            (true, false)
        );
        let toggle = if cfg!(target_os = "macos") {
            Modifiers {
                platform: true,
                ..Default::default()
            }
        } else {
            Modifiers {
                control: true,
                ..Default::default()
            }
        };
        assert_eq!(line_click(&press(toggle)), (false, true));
        assert_eq!(
            line_click(&press(Modifiers {
                shift: true,
                ..toggle
            })),
            (true, true)
        );
    }
}
