//! The commit message editor: a multi-line text with a caret, a selection and
//! an input-method composition, plus the subject rules the UI warns on.
//!
//! Like [`crate::text_input::TextInput`] this is plain data every test can
//! drive without a window. The host maps a keystroke with
//! [`crate::text_input::key_from_keystroke`], hands the [`Key`] to
//! [`Editor::key`], and implements `gpui::InputHandler` over the UTF-16 bridge
//! at the bottom so the input method composes in place. Nothing renders here.
//!
//! Offsets are bytes on char boundaries and `\n` is the one line break (`\r`
//! is an ordinary character; the paste path folds CRLF to `\n`).

use std::ops::Range;

use crate::text_input::{Key, Outcome, word_left, word_right};

/// Past this many characters the subject is long: the UI hints, nothing more.
pub const SUBJECT_SOFT_LIMIT: usize = 50;
/// The ruler column, and the length from which the subject counts as too long.
pub const SUBJECT_HARD_LIMIT: usize = 72;

/// One caret step. Whether it extends the selection is a separate argument,
/// so every step exists with and without shift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Movement {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
    WordLeft,
    WordRight,
}

impl Movement {
    /// The edge a plain movement collapses a selection to first: the one it
    /// heads for.
    fn is_backward(self) -> bool {
        matches!(
            self,
            Movement::Left | Movement::Up | Movement::LineStart | Movement::WordLeft
        )
    }
}

/// A multi-line text with a caret, a selection and an input-method
/// composition. Nothing here forbids a long subject or an empty message:
/// [`Editor::subject_len`] and [`Editor::has_subject`] are what the UI warns
/// on, and the host decides whether to commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Editor {
    text: String,
    /// Byte offset, always on a char boundary.
    cursor: usize,
    /// Selection anchor; `None`, or an offset equal to `cursor`, means the
    /// caret is a point.
    anchor: Option<usize>,
    /// The range the input method is composing in. While it exists the
    /// platform owns the keys and [`Editor::key`] ignores every one of them.
    marked: Option<Range<usize>>,
    /// The character column Up and Down head for, kept while the caret
    /// crosses lines shorter than it and dropped by anything else.
    last_column: Option<usize>,
}

impl Default for Editor {
    /// An empty editor, which is how every message starts.
    fn default() -> Self {
        Self::new("")
    }
}

impl Editor {
    /// An editor over `text` with the caret at its end.
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            cursor: text.len(),
            anchor: None,
            marked: None,
            last_column: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the text, putting the caret at the end with no selection and
    /// no composition; `false` (and no change at all) when the text is
    /// already that.
    pub fn set_text(&mut self, text: &str) -> bool {
        if self.text == text {
            return false;
        }
        self.text = text.to_owned();
        self.cursor = text.len();
        self.anchor = None;
        self.marked = None;
        self.last_column = None;
        true
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Ordered `(start, end)` byte offsets, `None` when the caret is a point.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        (anchor != self.cursor).then(|| (anchor.min(self.cursor), anchor.max(self.cursor)))
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (start, end) = self.selection()?;
        Some(&self.text[start..end])
    }

    /// The range the input method is composing in, `None` when none is.
    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    /// The first line.
    pub fn subject(&self) -> &str {
        self.text
            .split_once('\n')
            .map_or(&self.text, |(subject, _)| subject)
    }

    /// The subject in characters, which is what the limits count.
    pub fn subject_len(&self) -> usize {
        self.subject().chars().count()
    }

    /// Whether the first line can stand as a subject: a character besides
    /// whitespace, and not a `#` comment line (leading whitespace ignored).
    pub fn has_subject(&self) -> bool {
        let subject = self.subject().trim_start();
        !subject.is_empty() && !subject.starts_with('#')
    }

    /// The number of lines; an empty text is one empty line, and so is the
    /// line after a trailing `\n`.
    pub fn line_count(&self) -> usize {
        self.text.split('\n').count()
    }

    /// The bytes of line `line` without its `\n`; `None` past the last line.
    pub fn line_range(&self, line: usize) -> Option<Range<usize>> {
        let mut start = 0;
        for (index, piece) in self.text.split('\n').enumerate() {
            let end = start + piece.len();
            if index == line {
                return Some(start..end);
            }
            start = end + 1;
        }
        None
    }

    /// The `(line, character column)` of `offset`, clamped to the text and
    /// snapped back to the start of the character when `offset` sits inside
    /// one. The newline belongs to the line it ends.
    pub fn position_of(&self, offset: usize) -> (usize, usize) {
        let offset = self.snap_floor(offset);
        let line = self.text[..offset].matches('\n').count();
        let start = self.line_of(offset).start;
        (line, self.text[start..offset].chars().count())
    }

    /// The byte offset of `column` characters into line `line`, the column
    /// clamped to the line's length; `None` past the last line.
    pub fn offset_of(&self, line: usize, column: usize) -> Option<usize> {
        let range = self.line_range(line)?;
        let mut offset = range.start;
        for (used, ch) in self.text[range].chars().enumerate() {
            if used == column {
                break;
            }
            offset += ch.len_utf8();
        }
        Some(offset)
    }

    /// Inserts at the caret, replacing any selection; `\n` is welcome and the
    /// caret lands after the text. `false` when nothing changed.
    pub fn insert(&mut self, text: &str) -> bool {
        let range = self
            .selection()
            .map_or(self.cursor..self.cursor, |(start, end)| start..end);
        self.replace_range(range, text)
    }

    /// Replaces the text in `range` (byte offsets) and puts the caret after
    /// the new text, without a selection. Offsets are clamped to the text and
    /// shrunk to whole characters, so a half reported surrogate pair can
    /// never cut one apart. Ends any composition. `false` when neither text,
    /// caret, selection nor mark changed.
    pub fn replace_range(&mut self, range: Range<usize>, text: &str) -> bool {
        let range = self.snap_range(range);
        let changed = &self.text[range.clone()] != text
            || self.selection().is_some()
            || self.cursor != range.start + text.len()
            || self.marked.is_some();
        self.text.replace_range(range.clone(), text);
        self.cursor = range.start + text.len();
        self.anchor = None;
        self.marked = None;
        self.last_column = None;
        changed
    }

    /// The input method's setMarkedText: replaces `range` with `text`, marks
    /// the result as composing and selects `selected`, counted in characters
    /// from the start of `text`; `None` puts the caret right after it. A
    /// `None` range is the marked text while composing (the platform sends
    /// none for the text it is replacing), else the selection. Empty text
    /// ends the composition.
    pub fn replace_and_mark(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) {
        let range = range
            .map(|range| self.snap_range(range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| {
                self.selection()
                    .map_or(self.cursor..self.cursor, |(start, end)| start..end)
            });
        self.text.replace_range(range.clone(), text);
        let start = range.start;
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        let (anchor, cursor) = match selected {
            Some(selected) => (
                start + char_offset(text, selected.start),
                start + char_offset(text, selected.end),
            ),
            None => (start + text.len(), start + text.len()),
        };
        self.anchor = (anchor != cursor).then_some(anchor);
        self.cursor = cursor;
        self.last_column = None;
    }

    /// Ends the composition and keeps its text; `false` when none was under
    /// way.
    pub fn unmark(&mut self) -> bool {
        self.marked.take().is_some()
    }

    /// Deletes the selection, else the character before the caret (the line
    /// break too, which joins the lines).
    pub fn backspace(&mut self) -> bool {
        if self.take_selection() {
            return true;
        }
        match self.step_left() {
            Some(start) => self.replace_range(start..self.cursor, ""),
            None => false,
        }
    }

    /// Deletes the selection, else the character after the caret.
    pub fn delete(&mut self) -> bool {
        if self.take_selection() {
            return true;
        }
        match self.step_right() {
            Some(end) => self.replace_range(self.cursor..end, ""),
            None => false,
        }
    }

    /// Deletes the selection, else the word run before the caret.
    pub fn delete_word_backward(&mut self) -> bool {
        if self.take_selection() {
            return true;
        }
        let start = word_left(&self.text, self.cursor);
        self.replace_range(start..self.cursor, "")
    }

    /// Deletes the selection, else the word run after the caret.
    pub fn delete_word_forward(&mut self) -> bool {
        if self.take_selection() {
            return true;
        }
        let end = word_right(&self.text, self.cursor);
        self.replace_range(self.cursor..end, "")
    }

    /// Moves the caret one step. With `select` the anchor stays and the
    /// selection extends; without it a selection first collapses to the edge
    /// the movement heads for, and the step itself waits for the next press,
    /// like [`crate::text_input::TextInput`]. Up and Down head for the column
    /// the caret left, so a shorter line clamps the caret and a longer one
    /// restores it; past the first or last line they land on that line's
    /// start or end instead, like most editors. Home and End are the line's
    /// edges. `true` when the caret or the selection moved.
    pub fn move_cursor(&mut self, movement: Movement, select: bool) -> bool {
        if !matches!(movement, Movement::Up | Movement::Down) {
            self.last_column = None;
        }
        if select {
            let target = self.movement_target(movement);
            return self.extend(target);
        }
        if self.collapse(movement.is_backward()) {
            return true;
        }
        match self.movement_target(movement) {
            Some(target) if target != self.cursor => {
                self.cursor = target;
                true
            }
            _ => false,
        }
    }

    /// Selects the whole text; `false` when it is empty or already all
    /// selected.
    pub fn select_all(&mut self) -> bool {
        if self.text.is_empty() || self.selection() == Some((0, self.text.len())) {
            return false;
        }
        self.anchor = Some(0);
        self.cursor = self.text.len();
        self.last_column = None;
        true
    }

    /// The only entry point that edits from a key; paste goes through
    /// [`Editor::insert`] instead.
    ///
    /// While a composition is under way every key is [`Outcome::Ignored`]:
    /// the input method owns backspace and the arrows, and an edit here would
    /// cut its marked text in two. Otherwise Char and Paste insert, Enter
    /// breaks the line (shift-enter arrives as [`Key::Submit`], which has
    /// nothing to submit here), Copy and Cut report the selection, Escape is
    /// handed back, and anything that changed text or selection is
    /// [`Outcome::Changed`].
    pub fn key(&mut self, key: Key) -> Outcome {
        if self.is_composing() {
            return Outcome::Ignored;
        }
        match key {
            Key::Char(ch) => edited(self.insert(&ch.to_string())),
            Key::Paste(text) => edited(self.insert(&paste_text(&text))),
            Key::Enter | Key::Submit { .. } => edited(self.insert("\n")),
            Key::Left => self.moved(Movement::Left, false),
            Key::Right => self.moved(Movement::Right, false),
            Key::Up => self.moved(Movement::Up, false),
            Key::Down => self.moved(Movement::Down, false),
            Key::WordLeft => self.moved(Movement::WordLeft, false),
            Key::WordRight => self.moved(Movement::WordRight, false),
            Key::Home => self.moved(Movement::LineStart, false),
            Key::End => self.moved(Movement::LineEnd, false),
            Key::SelectLeft => self.moved(Movement::Left, true),
            Key::SelectRight => self.moved(Movement::Right, true),
            Key::SelectUp => self.moved(Movement::Up, true),
            Key::SelectDown => self.moved(Movement::Down, true),
            Key::SelectWordLeft => self.moved(Movement::WordLeft, true),
            Key::SelectWordRight => self.moved(Movement::WordRight, true),
            Key::SelectHome => self.moved(Movement::LineStart, true),
            Key::SelectEnd => self.moved(Movement::LineEnd, true),
            Key::SelectAll => edited(self.select_all()),
            Key::Backspace => edited(self.backspace()),
            Key::Delete => edited(self.delete()),
            Key::WordBackspace => edited(self.delete_word_backward()),
            Key::WordDelete => edited(self.delete_word_forward()),
            Key::Escape => Outcome::Escape,
            Key::Copy => Outcome::Copied(self.selected_text().map(str::to_string)),
            Key::Cut => self.cut(),
            Key::Unknown => Outcome::Ignored,
        }
    }

    /// `range` in UTF-16 units, the unit count the input method works in;
    /// an offset inside a character counts as its start.
    pub fn range_to_utf16(&self, range: Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    /// The byte range of `range` UTF-16 units, clamped to the text and
    /// shrunk to whole characters: a unit inside a surrogate pair leaves
    /// that character out of the range, and a range entirely inside one
    /// collapses after it. Never off a char boundary, so slicing with the
    /// result cannot panic.
    pub fn range_from_utf16(&self, range: Range<usize>) -> Range<usize> {
        self.snap_range(self.offset_from_utf16(range.start)..self.offset_before_utf16(range.end))
    }

    /// Movement with shift: the anchor stays, the caret walks.
    fn extend(&mut self, target: Option<usize>) -> bool {
        let Some(target) = target else {
            return false;
        };
        if target == self.cursor {
            return false;
        }
        self.anchor.get_or_insert(self.cursor);
        self.cursor = target;
        true
    }

    /// Collapses an existing selection to the edge the caret moves from; the
    /// step itself waits for the next press, like a native text field.
    fn collapse(&mut self, backward: bool) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        self.anchor = None;
        self.cursor = if backward { start } else { end };
        // The caret jumped: the column it left is nobody's now.
        self.last_column = None;
        true
    }

    fn moved(&mut self, movement: Movement, select: bool) -> Outcome {
        edited(self.move_cursor(movement, select))
    }

    /// Where `movement` lands from the caret; Up and Down remember the column
    /// they head for on the way.
    fn movement_target(&mut self, movement: Movement) -> Option<usize> {
        let cursor = self.cursor;
        match movement {
            Movement::Up => self.vertical_target(cursor, true),
            Movement::Down => self.vertical_target(cursor, false),
            Movement::Left => self.step_left(),
            Movement::Right => self.step_right(),
            Movement::LineStart => Some(self.line_of(cursor).start),
            Movement::LineEnd => Some(self.line_of(cursor).end),
            Movement::WordLeft => Some(word_left(&self.text, cursor)),
            Movement::WordRight => Some(word_right(&self.text, cursor)),
        }
    }

    /// The offset one line above (`up`) or below the caret, at the column the
    /// caret left; past the first or last line, the start or the end of the
    /// current one, like most editors.
    fn vertical_target(&mut self, cursor: usize, up: bool) -> Option<usize> {
        let (line, column) = self.position_of(cursor);
        let wanted = self.last_column.unwrap_or(column);
        self.last_column = Some(wanted);
        let target_line = if up {
            line.checked_sub(1)
        } else {
            Some(line + 1)
        };
        let within = target_line.and_then(|line| self.offset_of(line, wanted));
        Some(within.unwrap_or_else(|| {
            let current = self.line_of(cursor);
            if up { current.start } else { current.end }
        }))
    }

    /// The byte range (without its `\n`) of the line holding `offset`, which
    /// must be on a char boundary within the text; the newline belongs to the
    /// line it ends, the text end to the last line.
    fn line_of(&self, offset: usize) -> Range<usize> {
        let line = self.text[..offset].matches('\n').count();
        self.line_range(line)
            .expect("a line index below the line count")
    }

    fn step_left(&self) -> Option<usize> {
        self.text[..self.cursor]
            .chars()
            .next_back()
            .map(|ch| self.cursor - ch.len_utf8())
    }

    fn step_right(&self) -> Option<usize> {
        self.text[self.cursor..]
            .chars()
            .next()
            .map(|ch| self.cursor + ch.len_utf8())
    }

    /// Replaces the selection with nothing, leaving the caret at its start;
    /// always a change, since the selection goes.
    fn take_selection(&mut self) -> bool {
        self.selection()
            .is_some_and(|(start, end)| self.replace_range(start..end, ""))
    }

    fn cut(&mut self) -> Outcome {
        let selected = self.selected_text().map(str::to_string);
        self.take_selection();
        Outcome::Copied(selected)
    }

    /// Clamps to the text and shrinks to whole characters: the start moves
    /// forward to a boundary, the end backward, and a range left inside one
    /// character collapses after it.
    fn snap_range(&self, range: Range<usize>) -> Range<usize> {
        let start = self.snap_ceil(range.start);
        let end = self.snap_floor(range.end).max(start);
        start..end
    }

    /// The char boundary at or before `offset`, clamped to the text.
    fn snap_floor(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    /// The char boundary at or after `offset`, clamped to the text.
    fn snap_ceil(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset += 1;
        }
        offset
    }

    /// UTF-16 units before `offset`; an offset inside a character counts up
    /// to its start.
    fn offset_to_utf16(&self, offset: usize) -> usize {
        self.text[..self.snap_floor(offset)].encode_utf16().count()
    }

    /// The byte offset of UTF-16 unit `units`, moving forward to a char
    /// boundary when the unit is inside a surrogate pair; the text end past
    /// the last unit.
    fn offset_from_utf16(&self, units: usize) -> usize {
        let mut seen = 0;
        for (offset, ch) in self.text.char_indices() {
            if seen >= units {
                return offset;
            }
            seen += ch.len_utf16();
        }
        self.text.len()
    }

    /// The byte offset before UTF-16 unit `units`, moving backward to a char
    /// boundary when the unit is inside a surrogate pair; the text end past
    /// the last unit.
    fn offset_before_utf16(&self, units: usize) -> usize {
        let mut seen = 0;
        for (offset, ch) in self.text.char_indices() {
            if seen + ch.len_utf16() > units {
                return offset;
            }
            seen += ch.len_utf16();
        }
        self.text.len()
    }
}

fn edited(changed: bool) -> Outcome {
    if changed {
        Outcome::Changed
    } else {
        Outcome::Ignored
    }
}

/// Byte offset `chars` characters into `text`, its end past the last one.
fn char_offset(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(offset, _)| offset)
}

/// Clipboard text for the editor: line breaks stay, CRLF and CR included,
/// but all of them become `\n` so a message pasted from a Windows editor
/// holds one kind of break.
fn paste_text(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str, cursor: usize, anchor: Option<usize>) -> Editor {
        Editor {
            text: text.to_owned(),
            cursor,
            anchor,
            marked: None,
            last_column: None,
        }
    }

    fn assert_on_boundaries(editor: &Editor) {
        let text = editor.text();
        assert!(text.is_char_boundary(editor.cursor()), "{text:?}");
        assert!(editor.cursor() <= text.len());
        if let Some(anchor) = editor.anchor {
            assert!(text.is_char_boundary(anchor), "{text:?}");
        }
        if let Some(range) = editor.marked_range() {
            assert!(
                text.is_char_boundary(range.start) && text.is_char_boundary(range.end),
                "{text:?}"
            );
        }
    }

    fn positions(editor: &Editor) -> (usize, usize) {
        editor.position_of(editor.cursor())
    }

    // --- the model ---

    #[test]
    fn a_new_editor_starts_with_the_caret_at_the_end() {
        let mut editor = Editor::new("Fix\n\nbody");
        assert_eq!(
            (editor.text(), editor.cursor(), editor.selection()),
            ("Fix\n\nbody", 9, None)
        );
        assert_eq!(Editor::new(""), Editor::default());
        assert_eq!(editor.key(Key::End), Outcome::Ignored);
    }

    #[test]
    fn typed_chars_append() {
        let mut editor = Editor::new("");
        assert_eq!(editor.key(Key::Char('f')), Outcome::Changed);
        editor.key(Key::Char('中'));
        assert_eq!((editor.text(), editor.cursor()), ("f中", 4));
    }

    #[test]
    fn enter_breaks_the_line_and_splits_subject_from_body() {
        let mut editor = Editor::new("Fix");
        assert_eq!(editor.key(Key::Enter), Outcome::Changed);
        assert_eq!((editor.text(), editor.cursor()), ("Fix\n", 4));
        editor.key(Key::Char('b'));
        assert_eq!(
            (editor.text(), editor.subject(), editor.line_count()),
            ("Fix\nb", "Fix", 2)
        );

        assert_eq!(Editor::new("Fix\n\nbody").subject(), "Fix");
        assert_eq!(Editor::new("Fix").subject(), "Fix");
        assert_eq!(Editor::new("").line_count(), 1);
    }

    #[test]
    fn shift_enter_is_a_line_break_too() {
        let mut editor = Editor::new("ab");
        editor.key(Key::Home);
        assert_eq!(editor.key(Key::Submit { backward: true }), Outcome::Changed);
        assert_eq!((editor.text(), editor.cursor()), ("\nab", 1));
    }

    #[test]
    fn insert_replaces_the_selection() {
        let mut editor = editor("abcd", 3, Some(1));
        assert!(editor.insert("x"));
        assert_eq!(
            (editor.text(), editor.cursor(), editor.selection()),
            ("axd", 2, None)
        );
    }

    #[test]
    fn insert_of_nothing_changes_nothing_at_a_point_but_closes_a_selection() {
        let mut point = editor("ab", 1, None);
        assert!(!point.insert(""));
        // Inserting nothing over a selection is deleting the selection.
        let mut selected = editor("ab", 1, Some(0));
        assert!(selected.insert(""));
        assert_eq!(
            (selected.text(), selected.cursor(), selected.selection()),
            ("b", 0, None)
        );
    }

    #[test]
    fn set_text_resets_the_caret_the_selection_and_the_mark() {
        let mut editor = editor("ab", 1, Some(0));
        editor.marked = Some(0..1);
        assert!(!editor.set_text("ab"));
        assert_eq!(
            (editor.cursor(), editor.selection(), editor.marked_range()),
            (1, Some((0, 1)), Some(0..1))
        );
        assert!(editor.set_text("中文"));
        assert_eq!(
            (
                editor.text(),
                editor.cursor(),
                editor.selection(),
                editor.marked_range()
            ),
            ("中文", 6, None, None)
        );
    }

    // --- lines, subject and positions ---

    #[test]
    fn lines_are_cut_by_newlines_and_the_last_may_be_empty() {
        let editor = Editor::new("ab\ncd\n");
        assert_eq!(editor.line_count(), 3);
        assert_eq!(editor.line_range(0), Some(0..2));
        assert_eq!(editor.line_range(1), Some(3..5));
        assert_eq!(editor.line_range(2), Some(6..6));
        assert_eq!(editor.line_range(3), None);
        let empty = Editor::new("");
        assert_eq!((empty.line_count(), empty.line_range(0)), (1, Some(0..0)));
    }

    #[test]
    fn positions_round_trip_in_characters() {
        // a 0, 中 1..4, b 4, '\n' 5, c 6, d 7.
        let editor = Editor::new("a中b\ncd");
        assert_eq!(editor.position_of(4), (0, 2));
        assert_eq!(editor.position_of(5), (0, 3));
        assert_eq!(editor.position_of(6), (1, 0));
        assert_eq!(editor.position_of(8), (1, 2));
        // Past the end, and inside 中: the character's start.
        assert_eq!(editor.position_of(99), (1, 2));
        assert_eq!(editor.position_of(2), (0, 1));
        for (line, column, offset) in [
            (0, 0, 0),
            (0, 1, 1),
            (0, 2, 4),
            (0, 3, 5),
            (0, 9, 5),
            (1, 0, 6),
            (1, 2, 8),
            (1, 9, 8),
        ] {
            assert_eq!(editor.offset_of(line, column), Some(offset));
        }
        assert_eq!(editor.offset_of(2, 0), None);
    }

    #[test]
    fn the_subject_counts_characters() {
        assert_eq!(Editor::new("中文").subject_len(), 2);
        assert_eq!(Editor::new("a𝄞b").subject_len(), 3);
        assert_eq!(Editor::new("Fix\nmuch longer body 中").subject_len(), 3);
    }

    #[test]
    fn has_subject_needs_a_character_and_no_comment_marker() {
        for text in ["", "   ", "# comment", "  # comment", "\nFix"] {
            assert!(!Editor::new(text).has_subject(), "{text:?}");
        }
        for text in ["Fix: x", "  Fix", "Fix\n# a comment below"] {
            assert!(Editor::new(text).has_subject(), "{text:?}");
        }
    }

    // --- moving ---

    #[test]
    fn up_and_down_keep_the_wanted_column_across_shorter_lines() {
        let mut editor = Editor::new("abcd\nx\nabcdef");
        assert_eq!(positions(&editor), (2, 6));
        assert_eq!(editor.key(Key::Up), Outcome::Changed);
        assert_eq!(positions(&editor), (1, 1));
        assert_eq!(editor.key(Key::Up), Outcome::Changed);
        assert_eq!(positions(&editor), (0, 4));
        assert_eq!(editor.key(Key::Down), Outcome::Changed);
        assert_eq!(positions(&editor), (1, 1));
        assert_eq!(editor.key(Key::Down), Outcome::Changed);
        assert_eq!(positions(&editor), (2, 6));
    }

    #[test]
    fn up_on_the_first_line_goes_to_its_start_and_down_on_the_last_to_its_end() {
        let mut up = editor("ab\ncd", 2, None);
        assert_eq!(up.key(Key::Up), Outcome::Changed);
        assert_eq!(up.cursor(), 0);
        assert_eq!(up.key(Key::Up), Outcome::Ignored);
        let mut down = editor("ab\ncd", 3, None);
        assert_eq!(down.key(Key::Down), Outcome::Changed);
        assert_eq!(down.cursor(), 5);
        assert_eq!(down.key(Key::Down), Outcome::Ignored);
    }

    #[test]
    fn a_sideways_move_forgets_the_wanted_column() {
        let mut editor = Editor::new("abcdef\nx\nabcdef\nabcdef");
        editor.key(Key::Up);
        editor.key(Key::Up);
        assert_eq!(positions(&editor), (1, 1));
        editor.key(Key::Left);
        assert_eq!(editor.key(Key::Down), Outcome::Changed);
        assert_eq!(positions(&editor), (2, 0));
    }

    #[test]
    fn home_and_end_stay_on_the_line() {
        let mut plain = editor("ab\ncd", 5, None);
        assert_eq!(plain.key(Key::Home), Outcome::Changed);
        assert_eq!(plain.cursor(), 3);
        assert_eq!(plain.key(Key::Home), Outcome::Ignored);
        assert_eq!(plain.key(Key::End), Outcome::Changed);
        assert_eq!(plain.cursor(), 5);
        assert_eq!(plain.key(Key::End), Outcome::Ignored);
        let mut selecting = editor("ab\ncd", 4, None);
        assert_eq!(selecting.key(Key::SelectHome), Outcome::Changed);
        assert_eq!(selecting.selection(), Some((3, 4)));
        assert_eq!(selecting.key(Key::SelectEnd), Outcome::Changed);
        assert_eq!(selecting.selection(), Some((4, 5)));
    }

    #[test]
    fn left_and_right_cross_line_breaks() {
        let mut editor = editor("ab\ncd", 3, None);
        assert_eq!(editor.key(Key::Left), Outcome::Changed);
        assert_eq!(editor.cursor(), 2);
        for expected in [3, 4, 5] {
            assert_eq!(editor.key(Key::Right), Outcome::Changed);
            assert_eq!(editor.cursor(), expected);
        }
        assert_eq!(editor.key(Key::Right), Outcome::Ignored);
        assert_eq!(editor.key(Key::WordLeft), Outcome::Changed);
        assert_eq!(editor.cursor(), 3);
        assert_eq!(editor.key(Key::WordRight), Outcome::Changed);
        assert_eq!(editor.cursor(), 5);
    }

    #[test]
    fn a_plain_move_collapses_a_selection_first() {
        let mut left = editor("ab\ncd", 5, Some(0));
        assert_eq!(left.key(Key::Left), Outcome::Changed);
        assert_eq!((left.cursor(), left.selection()), (0, None));
        let mut down = editor("ab\ncd", 5, Some(0));
        assert_eq!(down.key(Key::Down), Outcome::Changed);
        assert_eq!((down.cursor(), down.selection()), (5, None));
    }

    #[test]
    fn select_moves_extend_from_the_anchor() {
        let mut editor = editor("ab\ncd", 3, None);
        assert_eq!(editor.key(Key::SelectEnd), Outcome::Changed);
        assert_eq!(editor.selection(), Some((3, 5)));
        assert_eq!(editor.key(Key::SelectHome), Outcome::Changed);
        assert_eq!((editor.cursor(), editor.selection()), (3, None));
        assert_eq!(editor.key(Key::SelectLeft), Outcome::Changed);
        assert_eq!(editor.selection(), Some((2, 3)));
    }

    #[test]
    fn select_up_and_down_extend() {
        let mut editor = Editor::new("abc\ndef\nghi");
        assert_eq!(editor.key(Key::SelectUp), Outcome::Changed);
        assert_eq!(
            (positions(&editor), editor.selection()),
            ((1, 3), Some((7, 11)))
        );
        assert_eq!(editor.selected_text(), Some("\nghi"));
        assert_eq!(editor.key(Key::SelectDown), Outcome::Changed);
        assert_eq!((editor.cursor(), editor.selection()), (11, None));
        assert_eq!(editor.key(Key::SelectDown), Outcome::Ignored);
    }

    // --- deleting ---

    #[test]
    fn word_deletes_follow_the_field() {
        let mut backward = editor("one.two three", 13, None);
        assert_eq!(backward.key(Key::WordBackspace), Outcome::Changed);
        assert_eq!((backward.text(), backward.cursor()), ("one.two ", 8));
        let mut forward = editor("one.two three", 0, None);
        assert_eq!(forward.key(Key::WordDelete), Outcome::Changed);
        assert_eq!((forward.text(), forward.cursor()), ("two three", 0));
        let mut selected = editor("one two", 7, Some(4));
        assert_eq!(selected.key(Key::WordBackspace), Outcome::Changed);
        assert_eq!((selected.text(), selected.cursor()), ("one ", 4));
    }

    #[test]
    fn backspace_and_delete_at_the_edges_are_ignored() {
        assert_eq!(editor("ab", 0, None).key(Key::Backspace), Outcome::Ignored);
        assert_eq!(editor("ab", 2, None).key(Key::Delete), Outcome::Ignored);
        assert_eq!(editor("", 0, None).key(Key::WordDelete), Outcome::Ignored);
    }

    #[test]
    fn backspace_at_a_line_start_joins_the_lines() {
        let mut editor = editor("ab\ncd", 3, None);
        assert_eq!(editor.key(Key::Backspace), Outcome::Changed);
        assert_eq!((editor.text(), editor.cursor()), ("abcd", 2));
    }

    // --- the selection and the clipboard ---

    #[test]
    fn select_all_then_copy_returns_the_whole_text() {
        let mut editor = Editor::new("Fix\nbody");
        assert_eq!(editor.key(Key::SelectAll), Outcome::Changed);
        assert_eq!(editor.selection(), Some((0, 8)));
        assert_eq!(
            editor.key(Key::Copy),
            Outcome::Copied(Some("Fix\nbody".to_owned()))
        );
        assert_eq!(
            (editor.text(), editor.selection()),
            ("Fix\nbody", Some((0, 8)))
        );
        assert_eq!(editor.key(Key::SelectAll), Outcome::Ignored);
        assert_eq!(Editor::new("").key(Key::SelectAll), Outcome::Ignored);
    }

    #[test]
    fn cut_returns_the_selection_and_deletes_it() {
        let mut editor = editor("abcd", 3, Some(1));
        assert_eq!(editor.key(Key::Cut), Outcome::Copied(Some("bc".to_owned())));
        assert_eq!(
            (editor.text(), editor.cursor(), editor.selection()),
            ("ad", 1, None)
        );
        assert_eq!(editor.key(Key::Copy), Outcome::Copied(None));
        assert_eq!(editor.key(Key::Cut), Outcome::Copied(None));
        assert_eq!(editor.text(), "ad");
    }

    #[test]
    fn escape_and_unknown_keys_leave_everything() {
        let mut editor = editor("abc", 1, Some(0));
        assert_eq!(editor.key(Key::Escape), Outcome::Escape);
        assert_eq!(editor.key(Key::Unknown), Outcome::Ignored);
        assert_eq!(
            (editor.text(), editor.cursor(), editor.selection()),
            ("abc", 1, Some((0, 1)))
        );
    }

    #[test]
    fn paste_keeps_line_breaks_and_folds_crlf() {
        let mut editor = Editor::new("x");
        editor.key(Key::Home);
        assert_eq!(
            editor.key(Key::Paste("a\r\nb\rc\n".into())),
            Outcome::Changed
        );
        assert_eq!((editor.text(), editor.cursor()), ("a\nb\nc\nx", 6));
    }

    // --- the input method ---

    #[test]
    fn replace_and_mark_sets_the_composing_range_and_every_key_is_ignored() {
        let mut editor = Editor::new("Fix");
        editor.replace_and_mark(Some(3..3), "zhong", None);
        assert_eq!((editor.text(), editor.cursor()), ("Fixzhong", 8));
        assert_eq!(editor.marked_range(), Some(3..8));
        assert!(editor.is_composing());
        for key in [
            Key::Char('x'),
            Key::Paste("y".into()),
            Key::Enter,
            Key::Backspace,
            Key::Delete,
            Key::Left,
            Key::Up,
            Key::SelectAll,
            Key::Escape,
            Key::Copy,
            Key::Cut,
        ] {
            assert_eq!(editor.key(key), Outcome::Ignored);
        }
        assert_eq!(
            (editor.text(), editor.cursor(), editor.selection()),
            ("Fixzhong", 8, None)
        );
        assert!(editor.unmark());
        assert!(!editor.is_composing());
        assert!(!editor.unmark());
        assert_eq!(editor.text(), "Fixzhong");
        assert_eq!(editor.key(Key::Char('!')), Outcome::Changed);
        assert_eq!(editor.text(), "Fixzhong!");
    }

    #[test]
    fn replace_and_mark_without_a_range_replaces_the_marked_text() {
        let mut editor = Editor::new("ab");
        editor.key(Key::Left);
        editor.replace_and_mark(Some(1..1), "n", None);
        assert_eq!((editor.text(), editor.marked_range()), ("anb", Some(1..2)));
        editor.replace_and_mark(None, "ni", None);
        assert_eq!(
            (editor.text(), editor.marked_range(), editor.cursor()),
            ("anib", Some(1..3), 3)
        );
        // Empty text ends the composition.
        editor.replace_and_mark(None, "", None);
        assert_eq!(
            (editor.text(), editor.marked_range(), editor.cursor()),
            ("ab", None, 1)
        );
    }

    #[test]
    fn replace_and_mark_without_a_range_or_a_mark_replaces_the_selection() {
        let mut editor = editor("abcd", 3, Some(1));
        editor.replace_and_mark(None, "中", None);
        assert_eq!(
            (editor.text(), editor.marked_range(), editor.cursor()),
            ("a中d", Some(1..4), 4)
        );
    }

    #[test]
    fn a_selection_inside_the_marked_text_counts_characters() {
        let mut editor = Editor::new("");
        editor.replace_and_mark(Some(0..0), "你好吗", Some(1..2));
        assert_eq!(editor.marked_range(), Some(0..9));
        assert_eq!(
            (editor.selection(), editor.selected_text(), editor.cursor()),
            (Some((3, 6)), Some("好"), 6)
        );
        editor.replace_and_mark(None, "你好吗", None);
        assert_eq!((editor.selection(), editor.cursor()), (None, 9));
        // Clamped to the marked text.
        editor.replace_and_mark(None, "你好吗", Some(2..99));
        assert_eq!((editor.selection(), editor.cursor()), (Some((6, 9)), 9));
    }

    #[test]
    fn edits_clear_the_marked_range() {
        let mut editor = Editor::new("ab");
        editor.replace_and_mark(Some(1..1), "n", None);
        assert!(editor.is_composing());
        editor.insert("x");
        assert!(!editor.is_composing());
        assert_eq!(editor.text(), "anxb");
        editor.replace_and_mark(Some(1..1), "n", None);
        assert!(editor.replace_range(1..2, "y"));
        assert!(!editor.is_composing());
        assert_eq!(editor.text(), "aynxb");
    }

    #[test]
    fn a_marked_range_inside_a_multibyte_character_snaps() {
        let mut editor = Editor::new("a𝄞b");
        editor.replace_and_mark(Some(2..3), "n", None);
        assert_eq!((editor.text(), editor.marked_range()), ("a𝄞nb", Some(5..6)));
        assert_on_boundaries(&editor);
    }

    // --- UTF-16 ---

    #[test]
    fn utf16_ranges_round_trip_on_char_boundaries() {
        let editor = Editor::new("aé中𝄞b");
        let boundaries = [0, 1, 3, 6, 10, 11];
        let units = [0, 1, 2, 3, 5, 6];
        for (index, &start) in boundaries.iter().enumerate() {
            for end in index..boundaries.len() {
                let bytes = start..boundaries[end];
                let utf16 = units[index]..units[end];
                assert_eq!(editor.range_to_utf16(bytes.clone()), utf16.clone());
                assert_eq!(editor.range_from_utf16(utf16), bytes);
            }
        }
    }

    #[test]
    fn range_from_utf16_snaps_inward_inside_a_surrogate_pair() {
        let editor = Editor::new("aé中𝄞b");
        // 𝄞 is units 3..5 and bytes 6..10; a unit in between is half a character.
        assert_eq!(editor.range_from_utf16(0..4), 0..6);
        assert_eq!(editor.range_from_utf16(4..6), 10..11);
        assert_eq!(editor.range_from_utf16(4..5), 10..10);
        assert_eq!(editor.range_from_utf16(4..4), 10..10);
        // Clamped to the length in units.
        assert_eq!(editor.range_from_utf16(3..99), 6..11);
        assert_eq!(editor.range_to_utf16(0..99), 0..6);
    }

    #[test]
    fn replace_range_snaps_inside_a_multibyte_character_instead_of_panicking() {
        let mut editor = editor("a𝄞b", 0, None);
        assert!(editor.replace_range(0..2, "x"));
        assert_eq!((editor.text(), editor.cursor()), ("x𝄞b", 1));
        assert!(editor.replace_range(2..6, "y"));
        assert_eq!((editor.text(), editor.cursor()), ("x𝄞y", 6));
        // A range entirely inside the character collapses after it.
        editor.replace_range(2..3, "z");
        assert_eq!((editor.text(), editor.cursor()), ("x𝄞zy", 6));
        assert!(!editor.replace_range(6..6, ""));
    }

    // --- the sweeps ---

    #[test]
    fn every_key_at_every_caret_stays_on_char_boundaries() {
        let text = "a中b🎉c\nd中";
        let boundaries: Vec<usize> = (0..=text.len())
            .filter(|offset| text.is_char_boundary(*offset))
            .collect();
        let keys = [
            Key::Char('x'),
            Key::Char('中'),
            Key::Char('🎉'),
            Key::Paste("🎉\n中".into()),
            Key::Enter,
            Key::Submit { backward: true },
            Key::Left,
            Key::Right,
            Key::Up,
            Key::Down,
            Key::WordLeft,
            Key::WordRight,
            Key::Home,
            Key::End,
            Key::Backspace,
            Key::Delete,
            Key::WordBackspace,
            Key::WordDelete,
            Key::SelectLeft,
            Key::SelectRight,
            Key::SelectUp,
            Key::SelectDown,
            Key::SelectWordLeft,
            Key::SelectWordRight,
            Key::SelectHome,
            Key::SelectEnd,
            Key::SelectAll,
            Key::Escape,
            Key::Copy,
            Key::Cut,
            Key::Unknown,
        ];
        for start in &boundaries {
            for anchor in &boundaries {
                for key in &keys {
                    let mut editor = Editor {
                        text: text.to_owned(),
                        cursor: *start,
                        anchor: (anchor != start).then_some(*anchor),
                        marked: None,
                        last_column: None,
                    };
                    editor.key(key.clone());
                    assert_on_boundaries(&editor);
                    editor.key(key.clone());
                    assert_on_boundaries(&editor);
                    editor.insert("🎉中x\n");
                    assert_on_boundaries(&editor);
                    editor.backspace();
                    editor.delete_word_forward();
                    assert_on_boundaries(&editor);
                }
            }
        }
    }

    #[test]
    fn every_movement_from_every_caret_stays_on_char_boundaries() {
        let text = "a中b🎉c\nd中";
        let boundaries: Vec<usize> = (0..=text.len())
            .filter(|offset| text.is_char_boundary(*offset))
            .collect();
        let movements = [
            Movement::Left,
            Movement::Right,
            Movement::Up,
            Movement::Down,
            Movement::LineStart,
            Movement::LineEnd,
            Movement::WordLeft,
            Movement::WordRight,
        ];
        for cursor in &boundaries {
            for select in [false, true] {
                let mut editor = Editor::new(text);
                editor.cursor = *cursor;
                for movement in movements {
                    editor.move_cursor(movement, select);
                    assert_on_boundaries(&editor);
                    editor.move_cursor(movement, select);
                    assert_on_boundaries(&editor);
                }
            }
        }
    }

    #[test]
    fn replace_range_with_any_offsets_stays_on_char_boundaries() {
        let text = "a中b🎉c\nd中";
        for start in 0..=text.len() {
            for end in 0..=text.len() {
                let mut editor = Editor::new(text);
                editor.replace_range(start..end, "🎉中");
                assert_on_boundaries(&editor);
                let range = editor.marked_range();
                editor.replace_and_mark(Some(start..end), "中🎉", Some(start..end));
                assert_on_boundaries(&editor);
                assert!(editor.marked_range().is_some() || range.is_none());
                editor.insert("x");
                assert_on_boundaries(&editor);
            }
        }
    }
}
