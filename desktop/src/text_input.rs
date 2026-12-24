//! A single-line text field: focus, caret, the keys that edit it, and its look.
//!
//! The editing rules live in [`TextInput`], plain data that any test can drive
//! without a window; [`render_input`] is the thin GPUI shell around it.

use gpui::{
    Context, Div, FocusHandle, InteractiveElement, KeyDownEvent, Keystroke, SharedString,
    StatefulInteractiveElement, Window, div, prelude::*, px,
};

use crate::theme;

const FIELD_HEIGHT: f32 = 26.0;
const FIELD_TEXT_SIZE: f32 = 12.0;
const FIELD_LINE_HEIGHT: f32 = 16.0;
/// Two stateful ids per field; several fields in one window need distinct ids.
const FIELD_ID: &str = "text-input";
const SCROLL_ID: &str = "text-input-text";

/// The text and caret of one single-line field. Pure data, so every editing
/// rule is testable without a window.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextInput {
    text: String,
    /// Byte offset, always on a char boundary.
    cursor: usize,
    /// Selection anchor; `None`, or a byte offset equal to `cursor`, means the
    /// caret is a point.
    anchor: Option<usize>,
}

/// One editing step, handed to the field by the host through [`TextInput::key`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Key {
    /// Typed text.
    Char(char),
    /// Text the host read from the clipboard for the paste shortcut; line
    /// breaks become spaces in a single-line field.
    Paste(String),
    Left,
    Right,
    /// The vertical arrows: nothing to move to in a single-line field, a line
    /// up or down in the commit editor.
    Up,
    Down,
    WordLeft,
    WordRight,
    Home,
    End,
    Backspace,
    Delete,
    WordBackspace,
    WordDelete,
    /// Movement that extends the selection instead of collapsing it.
    SelectLeft,
    SelectRight,
    SelectUp,
    SelectDown,
    SelectWordLeft,
    SelectWordRight,
    SelectHome,
    SelectEnd,
    SelectAll,
    /// Shift-enter (`backward: true`), or the forward submit a host passes on
    /// its own; [`key_from_keystroke`] hands a plain enter over as [`Key::Enter`].
    Submit {
        backward: bool,
    },
    /// Enter: a single-line field submits forward, the commit editor breaks
    /// the line.
    Enter,
    Escape,
    Copy,
    Cut,
    /// Anything the field does not edit with; the keystroke stays free for the
    /// workspace.
    Unknown,
}

/// What one key did, telling the host whether to re-render, submit or let the
/// keystroke through.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// No edit happened; the host must not consume the keystroke.
    Ignored,
    /// Text or selection moved; the host re-renders.
    Changed,
    /// Enter or shift-enter; the host starts or narrows its search.
    Submitted { backward: bool },
    /// Escape; the text is untouched and the host closes the bar.
    Escape,
    /// The selected text, `None` when the caret is a point. Cut has already
    /// deleted it.
    Copied(Option<String>),
}

impl TextInput {
    pub fn text(&self) -> &str {
        &self.text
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

    /// Replaces the text, putting the caret at the end with no selection;
    /// `false` (and no change at all) when the text is already that.
    pub fn set_text(&mut self, text: &str) -> bool {
        if self.text == text {
            return false;
        }
        self.text = text.to_owned();
        self.cursor = self.text.len();
        self.anchor = None;
        true
    }

    /// Empties the field; `false` when it was already empty.
    pub fn clear(&mut self) -> bool {
        self.set_text("")
    }

    /// The only entry point that edits from a key; paste goes through
    /// [`TextInput::insert`] instead.
    pub fn key(&mut self, key: Key) -> Outcome {
        match key {
            Key::Char(ch) => {
                self.insert(&ch.to_string());
                Outcome::Changed
            }
            Key::Paste(text) => {
                self.insert(&paste_text(&text));
                Outcome::Changed
            }
            Key::Left => self.move_left(),
            Key::Right => self.move_right(),
            Key::WordLeft => self.move_word_left(),
            Key::WordRight => self.move_word_right(),
            Key::Home => self.move_home(),
            Key::End => self.move_end(),
            Key::SelectLeft => self.move_extend(self.step_left()),
            Key::SelectRight => self.move_extend(self.step_right()),
            Key::SelectWordLeft => self.move_extend(Some(self.word_left())),
            Key::SelectWordRight => self.move_extend(Some(self.word_right())),
            Key::SelectHome => self.move_extend(Some(0)),
            Key::SelectEnd => self.move_extend(Some(self.text.len())),
            Key::SelectAll => self.select_all(),
            Key::Backspace => self.backspace(),
            Key::Delete => self.delete_forward(),
            Key::WordBackspace => self.delete_word(true),
            Key::WordDelete => self.delete_word(false),
            Key::Submit { backward } => Outcome::Submitted { backward },
            // Enter is how a single-line field submits: the keystroke mapping
            // cannot tell the field from the editor, only the focused model can.
            Key::Enter => Outcome::Submitted { backward: false },
            // No line above or below to move to.
            Key::Up | Key::Down | Key::SelectUp | Key::SelectDown => Outcome::Ignored,
            Key::Escape => Outcome::Escape,
            Key::Copy => Outcome::Copied(self.selected_text().map(str::to_string)),
            Key::Cut => self.cut(),
            Key::Unknown => Outcome::Ignored,
        }
    }

    /// Inserts at the caret, replacing any selection; the caret lands after the
    /// inserted text.
    pub fn insert(&mut self, text: &str) {
        self.take_selection();
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.anchor = None;
    }

    /// A movement without shift: collapse a selection first, else take the
    /// step. Ignored when nothing moves.
    fn move_left(&mut self) -> Outcome {
        let collapsed = self.collapse(true);
        self.finish_plain(self.step_left(), collapsed)
    }

    fn move_right(&mut self) -> Outcome {
        let collapsed = self.collapse(false);
        self.finish_plain(self.step_right(), collapsed)
    }

    fn move_word_left(&mut self) -> Outcome {
        let collapsed = self.collapse(true);
        self.finish_plain(Some(self.word_left()), collapsed)
    }

    fn move_word_right(&mut self) -> Outcome {
        let collapsed = self.collapse(false);
        self.finish_plain(Some(self.word_right()), collapsed)
    }

    fn move_home(&mut self) -> Outcome {
        let collapsed = self.collapse(true);
        self.finish_plain(Some(0), collapsed)
    }

    fn move_end(&mut self) -> Outcome {
        let collapsed = self.collapse(false);
        self.finish_plain(Some(self.text.len()), collapsed)
    }

    /// Collapses an existing selection to the edge the caret moves from; the
    /// step itself waits for the next press, like a native text field.
    fn collapse(&mut self, backward: bool) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        self.anchor = None;
        self.cursor = if backward { start } else { end };
        true
    }

    fn finish_plain(&mut self, target: Option<usize>, collapsed: bool) -> Outcome {
        if collapsed {
            return Outcome::Changed;
        }
        match target {
            Some(target) if target != self.cursor => {
                self.cursor = target;
                Outcome::Changed
            }
            _ => Outcome::Ignored,
        }
    }

    /// Movement with shift: the anchor stays, the caret walks.
    fn move_extend(&mut self, target: Option<usize>) -> Outcome {
        let Some(target) = target else {
            return Outcome::Ignored;
        };
        if target == self.cursor {
            return Outcome::Ignored;
        }
        self.anchor.get_or_insert(self.cursor);
        self.cursor = target;
        Outcome::Changed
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

    /// Word-left lands at the start of the word run before the caret, skipping
    /// whatever non-word run sits in between.
    fn word_left(&self) -> usize {
        word_left(&self.text, self.cursor)
    }

    /// Word-right mirrors [`TextInput::word_left`]: over the word run, then the
    /// non-word run, landing right before the next word.
    fn word_right(&self) -> usize {
        word_right(&self.text, self.cursor)
    }

    fn select_all(&mut self) -> Outcome {
        if self.text.is_empty() {
            return Outcome::Ignored;
        }
        self.anchor = Some(0);
        self.cursor = self.text.len();
        Outcome::Changed
    }

    /// Replaces the selection with nothing, leaving the caret at its start.
    fn take_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection() else {
            return false;
        };
        self.text.replace_range(start..end, "");
        self.cursor = start;
        self.anchor = None;
        true
    }

    fn backspace(&mut self) -> Outcome {
        if self.take_selection() {
            return Outcome::Changed;
        }
        match self.step_left() {
            Some(start) => {
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
                Outcome::Changed
            }
            None => Outcome::Ignored,
        }
    }

    fn delete_forward(&mut self) -> Outcome {
        if self.take_selection() {
            return Outcome::Changed;
        }
        match self.step_right() {
            Some(end) => {
                self.text.replace_range(self.cursor..end, "");
                Outcome::Changed
            }
            None => Outcome::Ignored,
        }
    }

    fn delete_word(&mut self, backward: bool) -> Outcome {
        if self.take_selection() {
            return Outcome::Changed;
        }
        let (start, end) = if backward {
            (self.word_left(), self.cursor)
        } else {
            (self.cursor, self.word_right())
        };
        if start == end {
            return Outcome::Ignored;
        }
        self.text.replace_range(start..end, "");
        self.cursor = start;
        Outcome::Changed
    }

    fn cut(&mut self) -> Outcome {
        let selected = self.selected_text().map(str::to_string);
        if selected.is_some() {
            self.take_selection();
        }
        Outcome::Copied(selected)
    }
}

/// Word runs are letters, digits (CJK included) and `_`; everything else,
/// punctuation and spaces alike, separates them.
pub(crate) fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Word-left lands at the start of the word run before `cursor`, skipping
/// whatever non-word run sits in between. Free of the field so the commit
/// editor steps over words the same way.
pub(crate) fn word_left(text: &str, cursor: usize) -> usize {
    let mut cursor = cursor;
    while let Some(ch) = text[..cursor].chars().next_back() {
        if is_word_char(ch) {
            break;
        }
        cursor -= ch.len_utf8();
    }
    while let Some(ch) = text[..cursor].chars().next_back() {
        if !is_word_char(ch) {
            break;
        }
        cursor -= ch.len_utf8();
    }
    cursor
}

/// Word-right mirrors [`word_left`]: over the word run, then the non-word
/// run, landing right before the next word.
pub(crate) fn word_right(text: &str, cursor: usize) -> usize {
    let mut cursor = cursor;
    while let Some(ch) = text[cursor..].chars().next() {
        if !is_word_char(ch) {
            break;
        }
        cursor += ch.len_utf8();
    }
    while let Some(ch) = text[cursor..].chars().next() {
        if is_word_char(ch) {
            break;
        }
        cursor += ch.len_utf8();
    }
    cursor
}

/// Whether `keystroke` is the platform's paste shortcut: ⌘V on macOS, Ctrl+V
/// elsewhere. The host then reads the clipboard and hands the text over as
/// [`Key::Paste`]; the clipboard is never read by the field itself.
pub fn is_paste(keystroke: &Keystroke) -> bool {
    #[cfg(target_os = "macos")]
    let modifier = keystroke.modifiers.platform;
    #[cfg(not(target_os = "macos"))]
    let modifier = keystroke.modifiers.control;
    modifier && !keystroke.modifiers.shift && keystroke.key == "v"
}

/// Clipboard text for a single-line field: every line break, CRLF included,
/// becomes one space.
fn paste_text(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

/// Maps a keystroke to an editing [`Key`]. ⌘ and ⌥ semantics follow macOS; on
/// Windows `ctrl` plays both roles. Typed text comes from `key_char`, which
/// `Keystroke::parse` never fills, so a bare single-character `key` is the
/// fallback; any key with ctrl/alt/⌘ held that the command lists below do not
/// claim is [`Key::Unknown`] and never typed text.
pub fn key_from_keystroke(keystroke: &Keystroke) -> Key {
    let modifiers = &keystroke.modifiers;
    let key = keystroke.key.as_str();
    let shift = modifiers.shift;

    #[cfg(target_os = "macos")]
    if modifiers.platform {
        return match (key, shift) {
            ("left", false) => Key::Home,
            ("left", true) => Key::SelectHome,
            ("right", false) => Key::End,
            ("right", true) => Key::SelectEnd,
            ("a", _) => Key::SelectAll,
            ("c", false) => Key::Copy,
            ("x", false) => Key::Cut,
            _ => Key::Unknown,
        };
    }

    #[cfg(not(target_os = "macos"))]
    if modifiers.control {
        return match (key, shift) {
            ("left", false) => Key::WordLeft,
            ("left", true) => Key::SelectWordLeft,
            ("right", false) => Key::WordRight,
            ("right", true) => Key::SelectWordRight,
            ("backspace", _) => Key::WordBackspace,
            ("delete", _) => Key::WordDelete,
            ("home", false) => Key::Home,
            ("home", true) => Key::SelectHome,
            ("end", false) => Key::End,
            ("end", true) => Key::SelectEnd,
            ("a", _) => Key::SelectAll,
            ("c", false) => Key::Copy,
            ("x", false) => Key::Cut,
            _ => Key::Unknown,
        };
    }

    #[cfg(target_os = "macos")]
    if modifiers.alt {
        return match (key, shift) {
            ("left", false) => Key::WordLeft,
            ("left", true) => Key::SelectWordLeft,
            ("right", false) => Key::WordRight,
            ("right", true) => Key::SelectWordRight,
            ("backspace", _) => Key::WordBackspace,
            ("delete", _) => Key::WordDelete,
            _ => Key::Unknown,
        };
    }

    // Ctrl and fn never edit on macOS; on Windows ctrl was handled above.
    if modifiers.control || modifiers.function {
        return Key::Unknown;
    }
    // Alt and the system key never edit on Windows either, so a menu or
    // history shortcut stays free while a field has the focus.
    #[cfg(not(target_os = "macos"))]
    if modifiers.alt || modifiers.platform {
        return Key::Unknown;
    }

    match (key, shift) {
        ("left", false) => Key::Left,
        ("left", true) => Key::SelectLeft,
        ("right", false) => Key::Right,
        ("right", true) => Key::SelectRight,
        ("up", false) => Key::Up,
        ("up", true) => Key::SelectUp,
        ("down", false) => Key::Down,
        ("down", true) => Key::SelectDown,
        ("home", false) => Key::Home,
        ("home", true) => Key::SelectHome,
        ("end", false) => Key::End,
        ("end", true) => Key::SelectEnd,
        ("backspace", _) => Key::Backspace,
        ("delete", _) => Key::Delete,
        ("enter", false) => Key::Enter,
        ("enter", true) => Key::Submit { backward: true },
        ("escape", _) => Key::Escape,
        _ => typed_char(keystroke),
    }
}

/// Typed text: `key_char` when the platform supplied one, else the bare key,
/// accepted only when it is a single character.
fn typed_char(keystroke: &Keystroke) -> Key {
    let text = keystroke
        .key_char
        .as_deref()
        .filter(|text| !text.is_empty())
        .unwrap_or(keystroke.key.as_str());
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Key::Char(ch),
        _ => Key::Unknown,
    }
}

/// Renders the field over `input`'s current state. The host creates
/// `focus_handle` with `cx.focus_handle()`, passes it here, and gets focus
/// tracking plus the focused border from `track_focus`.
///
/// `on_key` receives every keystroke the field sees; the host maps it with
/// [`key_from_keystroke`], applies it with [`TextInput::key`], and then:
///
/// - anything but [`Outcome::Ignored`] means re-render (`cx.notify()`);
/// - [`Outcome::Copied`] means `cx.write_to_clipboard(ClipboardItem::new_string(..))`;
/// - a paste means `cx.read_from_clipboard()` and [`TextInput::insert`];
/// - [`Outcome::Ignored`] must be left to propagate, so workspace shortcuts
///   keep working; consume an outcome with `cx.stop_propagation()`.
///
/// gpui dispatches keymap actions before key-down listeners, and a handled
/// action never reaches the listener, so the field carries the `TextInput`
/// key context: `crate::keys` binds the keys the field edits with to
/// [`gpui::NoAction`] under that context, which outranks the global bindings
/// while the field is focused and leaves them alone everywhere else.
pub fn render_input<V: 'static>(
    input: &TextInput,
    placeholder: &str,
    focus_handle: &FocusHandle,
    window: &Window,
    cx: &Context<V>,
    on_key: impl Fn(&mut V, &Keystroke, &mut Window, &mut Context<V>) + 'static,
) -> impl IntoElement {
    let focused = focus_handle.is_focused(window);
    let on_key = cx.listener(move |view, event: &KeyDownEvent, window, cx| {
        on_key(view, &event.keystroke, window, cx);
    });
    let click_focus = focus_handle.clone();
    div()
        .id(FIELD_ID)
        .key_context("TextInput")
        .flex()
        .items_center()
        .h(px(FIELD_HEIGHT))
        .px_2()
        .rounded(px(4.0))
        .bg(theme::surface())
        .border_1()
        .border_color(if focused {
            theme::accent()
        } else {
            theme::border()
        })
        .cursor_text()
        .track_focus(focus_handle)
        .on_click(move |_, window, cx| click_focus.focus(window, cx))
        .on_key_down(on_key)
        .child(text_row(input, placeholder, focused))
}

/// The text strip: horizontally scrollable so a long entry stays reachable
/// (wheel or trackpad; the caret does not drag the scroll offset along yet).
fn text_row(input: &TextInput, placeholder: &str, focused: bool) -> impl IntoElement {
    div()
        .id(SCROLL_ID)
        .flex_1()
        .overflow_x_scroll()
        .child(text_line(input, placeholder, focused))
}

/// One line of inline spans: text, selection highlight and caret, laid out
/// left to right without any absolute positioning.
fn text_line(input: &TextInput, placeholder: &str, focused: bool) -> Div {
    let mut line = div().flex().items_center().flex_none().whitespace_nowrap();
    if input.text().is_empty() {
        if focused {
            line = line.child(caret());
        }
        return line.child(theme::hint(placeholder));
    }
    match input.selection() {
        Some((start, end)) => {
            let text = input.text();
            line = line
                .child(text_span(&text[..start]))
                .child(text_span(&text[start..end]).bg(theme::selection()))
                .child(text_span(&text[end..]));
        }
        None if focused => {
            let (before, after) = input.text().split_at(input.cursor());
            line = line
                .child(text_span(before))
                .child(caret())
                .child(text_span(after));
        }
        None => line = line.child(text_span(input.text())),
    }
    line
}

fn text_span(text: &str) -> Div {
    div()
        .text_size(px(FIELD_TEXT_SIZE))
        .line_height(px(FIELD_LINE_HEIGHT))
        .text_color(theme::text())
        .child(SharedString::from(text.to_owned()))
}

/// The 1px caret bar, laid inline between the text spans.
fn caret() -> Div {
    div()
        .w(px(1.0))
        .h(px(FIELD_LINE_HEIGHT))
        .flex_none()
        .bg(theme::accent())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str, cursor: usize, anchor: Option<usize>) -> TextInput {
        TextInput {
            text: text.to_owned(),
            cursor,
            anchor,
        }
    }

    fn assert_on_boundaries(input: &TextInput) {
        let text = input.text();
        assert!(text.is_char_boundary(input.cursor()), "{text:?}");
        assert!(input.cursor() <= text.len());
        if let Some(anchor) = input.anchor {
            assert!(text.is_char_boundary(anchor), "{text:?}");
        }
    }

    // --- the model ---

    #[test]
    fn typed_chars_append() {
        let mut field = TextInput::default();
        assert_eq!(field.key(Key::Char('f')), Outcome::Changed);
        field.key(Key::Char('中'));
        assert_eq!((field.text(), field.cursor()), ("f中", 4));
    }

    #[test]
    fn insert_replaces_the_selection() {
        let mut field = input("abcd", 3, Some(1));
        field.insert("x");
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("axd", 2, None)
        );
    }

    #[test]
    fn insert_accepts_a_multichar_string_at_the_caret() {
        let mut field = input("ab", 1, None);
        field.insert("中🎉");
        assert_eq!((field.text(), field.cursor()), ("a中🎉b", 8));
    }

    #[test]
    fn left_and_right_step_over_cjk() {
        let mut field = input("a中b", 4, None);
        assert_eq!(field.key(Key::Left), Outcome::Changed);
        assert_eq!(field.cursor(), 1);
        assert_eq!(field.key(Key::Left), Outcome::Changed);
        assert_eq!(field.cursor(), 0);
        assert_eq!(field.key(Key::Left), Outcome::Ignored);
        assert_eq!(field.key(Key::Right), Outcome::Changed);
        assert_eq!(field.cursor(), 1);
        assert_eq!(field.key(Key::Right), Outcome::Changed);
        assert_eq!(field.cursor(), 4);
        assert_eq!(field.key(Key::Right), Outcome::Changed);
        assert_eq!(field.cursor(), 5);
        assert_eq!(field.key(Key::Right), Outcome::Ignored);
    }

    #[test]
    fn left_and_right_step_over_emoji() {
        let mut field = input("🎉a", 0, None);
        assert_eq!(field.key(Key::Right), Outcome::Changed);
        assert_eq!(field.cursor(), 4);
        assert_eq!(field.key(Key::Right), Outcome::Changed);
        assert_eq!(field.cursor(), 5);
        assert_eq!(field.key(Key::Right), Outcome::Ignored);
        assert_eq!(field.key(Key::Left), Outcome::Changed);
        assert_eq!(field.cursor(), 4);
        assert_eq!(field.key(Key::Left), Outcome::Changed);
        assert_eq!(field.cursor(), 0);
    }

    #[test]
    fn home_and_end_jump_and_stay() {
        let mut field = input("abc", 1, None);
        assert_eq!(field.key(Key::Home), Outcome::Changed);
        assert_eq!(field.cursor(), 0);
        assert_eq!(field.key(Key::Home), Outcome::Ignored);
        assert_eq!(field.key(Key::End), Outcome::Changed);
        assert_eq!(field.cursor(), 3);
        assert_eq!(field.key(Key::End), Outcome::Ignored);
    }

    #[test]
    fn select_extends_from_the_anchor() {
        let mut field = input("abcde", 2, None);
        assert_eq!(field.key(Key::SelectEnd), Outcome::Changed);
        assert_eq!(field.selection(), Some((2, 5)));
        assert_eq!(field.selected_text(), Some("cde"));
        assert_eq!(field.key(Key::SelectHome), Outcome::Changed);
        assert_eq!(field.selection(), Some((0, 2)));
        assert_eq!(field.selected_text(), Some("ab"));
    }

    #[test]
    fn plain_movement_collapses_to_the_selection_edge() {
        let mut field = input("abcd", 3, Some(1));
        assert_eq!(field.key(Key::Right), Outcome::Changed);
        assert_eq!((field.cursor(), field.selection()), (3, None));
        assert_eq!(field.key(Key::Left), Outcome::Changed);
        assert_eq!(field.cursor(), 2);
    }

    #[test]
    fn plain_left_from_a_selection_lands_at_its_start() {
        let mut field = input("abcd", 3, Some(1));
        field.key(Key::Left);
        assert_eq!((field.cursor(), field.selection()), (1, None));
    }

    #[test]
    fn word_left_walks_word_starts_across_punctuation() {
        let mut field = input("one.two three", 13, None);
        assert_eq!(field.key(Key::WordLeft), Outcome::Changed);
        assert_eq!(field.cursor(), 8);
        assert_eq!(field.key(Key::WordLeft), Outcome::Changed);
        assert_eq!(field.cursor(), 4);
        assert_eq!(field.key(Key::WordLeft), Outcome::Changed);
        assert_eq!(field.cursor(), 0);
    }

    #[test]
    fn word_right_walks_word_ends_across_punctuation() {
        let mut field = input("one.two three", 0, None);
        for expected in [4, 8, 13] {
            assert_eq!(field.key(Key::WordRight), Outcome::Changed);
            assert_eq!(field.cursor(), expected);
        }
        assert_eq!(field.key(Key::WordRight), Outcome::Ignored);
    }

    #[test]
    fn word_movement_from_inside_a_word_goes_to_its_edge() {
        let mut field = input("one.two", 2, None);
        field.key(Key::WordLeft);
        assert_eq!(field.cursor(), 0);
        field.key(Key::WordRight);
        assert_eq!(field.cursor(), 4);
    }

    #[test]
    fn select_word_moves_extend_the_selection() {
        let mut field = input("one two", 7, None);
        assert_eq!(field.key(Key::SelectWordLeft), Outcome::Changed);
        assert_eq!(field.selection(), Some((4, 7)));
        assert_eq!(field.selected_text(), Some("two"));
        assert_eq!(field.key(Key::SelectWordLeft), Outcome::Changed);
        assert_eq!(field.selection(), Some((0, 7)));
        assert_eq!(field.selected_text(), Some("one two"));
    }

    #[test]
    fn word_backspace_deletes_the_word_run() {
        let mut field = input("one.two three", 13, None);
        assert_eq!(field.key(Key::WordBackspace), Outcome::Changed);
        assert_eq!((field.text(), field.cursor()), ("one.two ", 8));
    }

    #[test]
    fn word_delete_deletes_the_word_run() {
        let mut field = input("one.two three", 0, None);
        assert_eq!(field.key(Key::WordDelete), Outcome::Changed);
        assert_eq!((field.text(), field.cursor()), ("two three", 0));
    }

    #[test]
    fn word_backspace_with_a_selection_deletes_the_selection() {
        let mut field = input("one two", 7, Some(4));
        assert_eq!(field.key(Key::WordBackspace), Outcome::Changed);
        assert_eq!((field.text(), field.cursor()), ("one ", 4));
    }

    #[test]
    fn select_all_selects_and_a_char_replaces() {
        let mut field = input("abc", 3, None);
        assert_eq!(field.key(Key::SelectAll), Outcome::Changed);
        assert_eq!(field.selection(), Some((0, 3)));
        assert_eq!(field.key(Key::Char('x')), Outcome::Changed);
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("x", 1, None)
        );
    }

    #[test]
    fn select_all_on_an_empty_field_is_ignored() {
        let mut field = TextInput::default();
        assert_eq!(field.key(Key::SelectAll), Outcome::Ignored);
        assert_eq!(field.selection(), None);
    }

    #[test]
    fn backspace_and_delete_replace_a_selection() {
        let mut backspace = input("abcd", 3, Some(1));
        assert_eq!(backspace.key(Key::Backspace), Outcome::Changed);
        assert_eq!((backspace.text(), backspace.cursor()), ("ad", 1));
        let mut delete = input("abcd", 3, Some(1));
        assert_eq!(delete.key(Key::Delete), Outcome::Changed);
        assert_eq!((delete.text(), delete.cursor()), ("ad", 1));
    }

    #[test]
    fn backspace_on_empty_and_delete_at_end_are_ignored() {
        let mut empty = TextInput::default();
        assert_eq!(empty.key(Key::Backspace), Outcome::Ignored);
        assert_eq!(empty.key(Key::Delete), Outcome::Ignored);
        let mut full = input("ab", 2, None);
        assert_eq!(full.key(Key::Delete), Outcome::Ignored);
    }

    #[test]
    fn backspace_deletes_a_whole_emoji() {
        let mut field = input("a🎉", 5, None);
        assert_eq!(field.key(Key::Backspace), Outcome::Changed);
        assert_eq!((field.text(), field.cursor()), ("a", 1));
    }

    #[test]
    fn select_at_a_boundary_is_ignored() {
        let mut start = input("ab", 0, None);
        assert_eq!(start.key(Key::SelectLeft), Outcome::Ignored);
        assert_eq!(start.selection(), None);
        let mut end = input("ab", 2, None);
        assert_eq!(end.key(Key::SelectRight), Outcome::Ignored);
        assert_eq!(end.selection(), None);
    }

    #[test]
    fn submit_reports_the_direction_and_edits_nothing() {
        let mut field = input("abc", 1, Some(0));
        assert_eq!(
            field.key(Key::Submit { backward: false }),
            Outcome::Submitted { backward: false }
        );
        assert_eq!(
            field.key(Key::Submit { backward: true }),
            Outcome::Submitted { backward: true }
        );
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("abc", 1, Some((0, 1)))
        );
    }

    #[test]
    fn escape_returns_without_touching_anything() {
        let mut field = input("abc", 1, Some(0));
        assert_eq!(field.key(Key::Escape), Outcome::Escape);
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("abc", 1, Some((0, 1)))
        );
    }

    #[test]
    fn set_text_reports_whether_anything_changed() {
        let mut field = input("ab", 1, Some(0));
        assert!(!field.set_text("ab"));
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("ab", 1, Some((0, 1)))
        );
        assert!(field.set_text("abc"));
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("abc", 3, None)
        );
    }

    #[test]
    fn clear_empties_once() {
        let mut field = input("ab", 2, Some(0));
        assert!(field.clear());
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("", 0, None)
        );
        assert!(!field.clear());
    }

    #[test]
    fn cut_returns_the_selection_and_deletes_it() {
        let mut field = input("abcd", 3, Some(1));
        assert_eq!(field.key(Key::Cut), Outcome::Copied(Some("bc".to_owned())));
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("ad", 1, None)
        );
    }

    #[test]
    fn copy_returns_the_selection_and_keeps_the_text() {
        let mut field = input("abcd", 3, Some(1));
        assert_eq!(field.key(Key::Copy), Outcome::Copied(Some("bc".to_owned())));
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("abcd", 3, Some((1, 3)))
        );
    }

    #[test]
    fn copy_and_cut_without_a_selection_copy_nothing() {
        let mut field = input("ab", 1, None);
        assert_eq!(field.key(Key::Copy), Outcome::Copied(None));
        assert_eq!(field.key(Key::Cut), Outcome::Copied(None));
        assert_eq!(field.text(), "ab");
    }

    #[test]
    fn an_unknown_key_edits_nothing() {
        let mut field = input("ab", 1, None);
        assert_eq!(field.key(Key::Unknown), Outcome::Ignored);
        assert_eq!((field.text(), field.cursor()), ("ab", 1));
    }

    #[test]
    fn every_key_at_every_caret_stays_on_char_boundaries() {
        let text = "a中b🎉c";
        let boundaries: Vec<usize> = (0..=text.len())
            .filter(|offset| text.is_char_boundary(*offset))
            .collect();
        let keys = [
            Key::Char('x'),
            Key::Char('中'),
            Key::Char('🎉'),
            Key::Left,
            Key::Right,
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
            Key::SelectWordLeft,
            Key::SelectWordRight,
            Key::SelectHome,
            Key::SelectEnd,
            Key::SelectAll,
            Key::Submit { backward: false },
            Key::Submit { backward: true },
            Key::Enter,
            Key::Up,
            Key::Down,
            Key::SelectUp,
            Key::SelectDown,
            Key::Escape,
            Key::Copy,
            Key::Cut,
            Key::Unknown,
        ];
        for start in &boundaries {
            for anchor in &boundaries {
                for key in &keys {
                    let mut field = TextInput {
                        text: text.to_owned(),
                        cursor: *start,
                        anchor: (anchor != start).then_some(*anchor),
                    };
                    field.key(key.clone());
                    assert_on_boundaries(&field);
                    field.key(key.clone());
                    assert_on_boundaries(&field);
                    field.insert("🎉中x");
                    assert_on_boundaries(&field);
                }
            }
        }
    }

    // --- the keystroke mapping ---

    /// `with_simulated_ime` stands in for the platform, which fills `key_char`
    /// for every typed character; `Keystroke::parse` never does.
    fn typed(source: &'static str) -> Key {
        key_from_keystroke(&Keystroke::parse(source).unwrap().with_simulated_ime())
    }

    fn mapped(source: &'static str) -> Key {
        key_from_keystroke(&Keystroke::parse(source).unwrap())
    }

    /// The keystroke for a letter under the platform's edit modifier.
    #[cfg(target_os = "macos")]
    fn mapped_edit(key: &'static str) -> Key {
        Keystroke::parse_with_os(&format!("cmd-{key}"), gpui::OperatingSystem::Mac)
            .map(|keystroke| key_from_keystroke(&keystroke))
            .expect("a valid keystroke")
    }

    #[cfg(not(target_os = "macos"))]
    fn mapped_edit(key: &'static str) -> Key {
        Keystroke::parse_with_os(&format!("ctrl-{key}"), gpui::OperatingSystem::Windows)
            .map(|keystroke| key_from_keystroke(&keystroke))
            .expect("a valid keystroke")
    }

    #[test]
    fn plain_and_shifted_chars_map_to_char() {
        assert_eq!(typed("a"), Key::Char('a'));
        assert_eq!(typed("A"), Key::Char('A'));
        // The fallback for keystrokes built without key_char.
        assert_eq!(mapped("z"), Key::Char('z'));
    }

    #[test]
    fn enter_submits_forward_and_shift_enter_backward() {
        assert_eq!(mapped("enter"), Key::Enter);
        assert_eq!(mapped("shift-enter"), Key::Submit { backward: true });
        // The find bar, the file filter and the ignore menu all submit on
        // Enter through this path, whatever the mapping calls the key.
        let mut field = input("abc", 1, Some(0));
        assert_eq!(
            field.key(Key::Enter),
            Outcome::Submitted { backward: false }
        );
        assert_eq!(
            field.key(Key::Submit { backward: false }),
            Outcome::Submitted { backward: false }
        );
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("abc", 1, Some((0, 1)))
        );
    }

    #[test]
    fn the_vertical_arrows_edit_nothing_in_a_single_line_field() {
        let mut field = input("ab", 1, Some(0));
        for key in [Key::Up, Key::Down, Key::SelectUp, Key::SelectDown] {
            assert_eq!(field.key(key), Outcome::Ignored);
        }
        assert_eq!(
            (field.text(), field.cursor(), field.selection()),
            ("ab", 1, Some((0, 1)))
        );
    }

    #[test]
    fn escape_maps_to_escape() {
        assert_eq!(mapped("escape"), Key::Escape);
    }

    #[test]
    fn a_paste_replaces_the_selection_and_flattens_line_breaks() {
        let mut field = TextInput::default();
        field.set_text("one two");
        field.key(Key::Home);
        field.key(Key::SelectRight);
        assert_eq!(
            field.key(Key::Paste("three\r\nfour\nfive".into())),
            Outcome::Changed
        );
        assert_eq!(field.text(), "three four fivene two");
        assert_eq!(field.cursor(), "three four five".len());
        assert_eq!(field.selection(), None);
        // A bare ⌘V maps to nothing here: the host reads the clipboard.
        assert_eq!(mapped_edit("v"), Key::Unknown);
    }

    #[test]
    fn the_paste_shortcut_is_the_edit_modifier_with_v() {
        #[cfg(target_os = "macos")]
        let (paste, other) = ("cmd-v", "ctrl-v");
        #[cfg(not(target_os = "macos"))]
        let (paste, other) = ("ctrl-v", "cmd-v");
        assert!(is_paste(&Keystroke::parse(paste).unwrap()));
        assert!(!is_paste(&Keystroke::parse(other).unwrap()));
        assert!(!is_paste(&Keystroke::parse("v").unwrap()));
        assert!(!is_paste(&Keystroke::parse("shift-v").unwrap()));
    }

    #[test]
    fn arrows_home_and_end_map_with_and_without_shift() {
        assert_eq!(mapped("left"), Key::Left);
        assert_eq!(mapped("shift-left"), Key::SelectLeft);
        assert_eq!(mapped("right"), Key::Right);
        assert_eq!(mapped("shift-right"), Key::SelectRight);
        assert_eq!(mapped("up"), Key::Up);
        assert_eq!(mapped("shift-up"), Key::SelectUp);
        assert_eq!(mapped("down"), Key::Down);
        assert_eq!(mapped("shift-down"), Key::SelectDown);
        assert_eq!(mapped("home"), Key::Home);
        assert_eq!(mapped("shift-home"), Key::SelectHome);
        assert_eq!(mapped("end"), Key::End);
        assert_eq!(mapped("shift-end"), Key::SelectEnd);
    }

    #[test]
    fn backspace_and_delete_map_regardless_of_shift() {
        assert_eq!(mapped("backspace"), Key::Backspace);
        assert_eq!(mapped("shift-backspace"), Key::Backspace);
        assert_eq!(mapped("delete"), Key::Delete);
    }

    // The edit modifiers differ per platform: cmd and option on macOS, ctrl
    // elsewhere. Both families are covered so each CI runner checks its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn cmd_arrows_are_home_and_end() {
        assert_eq!(mapped("cmd-left"), Key::Home);
        assert_eq!(mapped("cmd-right"), Key::End);
        assert_eq!(mapped("cmd-shift-left"), Key::SelectHome);
        assert_eq!(mapped("cmd-shift-right"), Key::SelectEnd);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn ctrl_arrows_are_word_moves_and_home_end() {
        assert_eq!(mapped("ctrl-left"), Key::WordLeft);
        assert_eq!(mapped("ctrl-right"), Key::WordRight);
        assert_eq!(mapped("ctrl-shift-left"), Key::SelectWordLeft);
        assert_eq!(mapped("ctrl-shift-right"), Key::SelectWordRight);
        assert_eq!(mapped("ctrl-backspace"), Key::WordBackspace);
        assert_eq!(mapped("ctrl-delete"), Key::WordDelete);
        assert_eq!(mapped("ctrl-home"), Key::Home);
        assert_eq!(mapped("ctrl-shift-end"), Key::SelectEnd);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn option_is_the_macos_word_modifier() {
        assert_eq!(mapped("alt-left"), Key::WordLeft);
        assert_eq!(mapped("alt-right"), Key::WordRight);
        assert_eq!(mapped("alt-shift-left"), Key::SelectWordLeft);
        assert_eq!(mapped("alt-backspace"), Key::WordBackspace);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn alt_and_cmd_are_not_edit_modifiers_elsewhere() {
        assert_eq!(mapped("alt-left"), Key::Unknown);
        assert_eq!(mapped("alt-backspace"), Key::Unknown);
        assert_eq!(mapped("cmd-a"), Key::Unknown);
        assert_eq!(mapped("cmd-c"), Key::Unknown);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cmd_letter_commands_map() {
        assert_eq!(mapped("cmd-a"), Key::SelectAll);
        assert_eq!(mapped("cmd-c"), Key::Copy);
        assert_eq!(mapped("cmd-x"), Key::Cut);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn ctrl_letter_commands_map() {
        assert_eq!(mapped("ctrl-a"), Key::SelectAll);
        assert_eq!(mapped("ctrl-c"), Key::Copy);
        assert_eq!(mapped("ctrl-x"), Key::Cut);
    }

    #[test]
    fn tab_and_the_find_modifier_letter_are_unknown() {
        assert_eq!(mapped("tab"), Key::Unknown);
        assert_eq!(mapped_edit("f"), Key::Unknown);
        assert_eq!(mapped_edit("v"), Key::Unknown);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn option_composed_characters_are_not_typed_text() {
        let keystroke = Keystroke {
            modifiers: gpui::Modifiers {
                alt: true,
                ..Default::default()
            },
            key: "s".to_owned(),
            key_char: Some("ß".to_owned()),
        };
        assert_eq!(key_from_keystroke(&keystroke), Key::Unknown);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ctrl_and_function_are_not_edit_modifiers_on_macos() {
        let ctrl = Keystroke {
            modifiers: gpui::Modifiers {
                control: true,
                ..Default::default()
            },
            key: "left".to_owned(),
            key_char: None,
        };
        assert_eq!(key_from_keystroke(&ctrl), Key::Unknown);
        assert_eq!(mapped("fn-left"), Key::Unknown);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn function_keys_are_not_edit_keys_elsewhere() {
        assert_eq!(mapped("fn-left"), Key::Unknown);
        assert_eq!(mapped("f3"), Key::Unknown);
    }

    #[test]
    fn copy_works_even_when_the_platform_supplies_key_char() {
        let keystroke = Keystroke {
            modifiers: gpui::Modifiers {
                #[cfg(target_os = "macos")]
                platform: true,
                #[cfg(not(target_os = "macos"))]
                control: true,
                ..Default::default()
            },
            key: "c".to_owned(),
            key_char: Some("c".to_owned()),
        };
        assert_eq!(key_from_keystroke(&keystroke), Key::Copy);
    }

    #[test]
    fn a_multi_character_key_without_key_char_is_unknown() {
        let keystroke = Keystroke {
            modifiers: gpui::Modifiers::default(),
            key: "pageup".to_owned(),
            key_char: None,
        };
        assert_eq!(key_from_keystroke(&keystroke), Key::Unknown);
    }
}
