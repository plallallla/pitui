//! UI-free state of the diff viewer: what is compared, the rows on screen, find
//! and the per-file scroll memory.
//!
//! The patch column is a flat list of rows derived from the parsed patch, so
//! every rule that shapes it — unified or side by side, wrapping, inline
//! highlighting, what a find match points at — is plain data here and stays
//! testable without a GPUI context. Running Git stays with the caller:
//! [`DiffView::show`] hands back a [`PatchRequest`] and [`DiffView::apply`]
//! takes the answer, which a response to a superseded request never reaches.

use std::collections::HashMap;

use pitui_core::{
    DiffCellKind, DiffHunk, DiffLineKind, FilePatch, GitPath, inline_changes, parse_file_patch,
    side_by_side_rows,
};
use pitui_git::GitFailure;
use pitui_git::desktop::{DiffEnd, PatchContext, PatchText};

use crate::file_tree::FileEntry;
use crate::state::sanitize_failure;
use crate::syntax;

/// How the patch of the selected file is laid out.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DiffLayout {
    /// One column: deletions above the additions that replaced them.
    #[default]
    Unified,
    /// The old file on the left, the new one on the right.
    SideBySide,
}

/// What the patch shows beyond which ends are compared.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiffOptions {
    pub layout: DiffLayout,
    pub context: PatchContext,
    pub ignore_space: bool,
    /// Long lines continue on the next row instead of running off the column.
    pub wrap: bool,
    /// Mark spaces and tabs; the renderer draws them, no row depends on it.
    pub show_whitespace: bool,
    /// Highlight the changed words inside a modified line.
    pub inline_highlight: bool,
    /// Colour the rows by the file's language; the renderer draws the colours,
    /// no row depends on them.
    pub syntax: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            layout: DiffLayout::Unified,
            context: PatchContext::Lines(3),
            ignore_space: false,
            wrap: true,
            show_whitespace: false,
            inline_highlight: true,
            syntax: true,
        }
    }
}

/// Which patch is on screen: the two ends and the file, with its status and
/// rename so the header can say what happened to it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffTarget {
    pub base: DiffEnd,
    pub target: DiffEnd,
    pub entry: FileEntry,
}

impl DiffLayout {
    /// The other layout, for the header's toggle.
    pub fn other(self) -> Self {
        match self {
            Self::Unified => Self::SideBySide,
            Self::SideBySide => Self::Unified,
        }
    }
}

/// The next setting of the header's context cycle: 3 → 1 → 5 → 10 → whole file.
pub fn next_context(context: PatchContext) -> PatchContext {
    match context {
        PatchContext::Lines(3) => PatchContext::Lines(1),
        PatchContext::Lines(1) => PatchContext::Lines(5),
        PatchContext::Lines(5) => PatchContext::Lines(10),
        PatchContext::Lines(_) => PatchContext::WholeFile,
        PatchContext::WholeFile => PatchContext::Lines(3),
    }
}

/// Identifies one patch request; `options` are the ones Git sees, so a response
/// to a request made with other context or whitespace settings is stale.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchRequest {
    pub sequence: u64,
    pub target: DiffTarget,
    pub context: PatchContext,
    pub ignore_space: bool,
}

/// One cell of a row: a line of one side (or of a unified row), with its line
/// numbers `[old, new]` (unified rows carry both; split rows carry one each),
/// the changed byte ranges of `text` for inline highlighting, the syntax
/// colouring of `text`, and whether the row is a continuation of the line
/// above after wrapping.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffCell {
    pub numbers: [Option<u32>; 2],
    pub kind: DiffCellKind,
    pub text: String,
    pub inline: Vec<(usize, usize)>,
    /// One span per coloured run of `text`, as byte offsets into it. Empty
    /// when the syntax option is off, the file's language is unknown, the
    /// patch is binary, or the text is oversized — the sum of the row texts
    /// over 256 KiB or more than 5000 rows.
    pub spans: Vec<syntax::Span>,
    pub continuation: bool,
}

/// Which sides of the patch on screen end without a trailing newline.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoNewline {
    /// The old side's last line.
    pub old: bool,
    /// The new side's last line.
    pub new: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffRow {
    /// Hunk the row belongs to.
    pub hunk: usize,
    /// The `@@ … @@` line as a row of its own.
    pub header: Option<String>,
    /// Index into `hunks()[hunk].lines` of the line each cell shows, left then
    /// right: what a line-level selection names. A hunk header names none, a
    /// unified row keeps its line on the left, and every row a wrapped line
    /// continues repeats the index of that line, so clicking any piece of it
    /// selects the line.
    pub lines: [Option<usize>; 2],
    pub left: DiffCell,
    /// `None` in unified layout.
    pub right: Option<DiffCell>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FindState {
    pub query: String,
    /// `(row, start, end)` of every match, in row order and left before right.
    pub matches: Vec<(usize, usize, usize)>,
    /// Index into `matches`.
    pub current: Option<usize>,
}

/// A file inside one comparison: its path and the path a rename brought it from.
type ScrollKey = (GitPath, Option<GitPath>);

/// State of the patch column: the file on screen, its rows as the options shape
/// them, the find field and where each file was scrolled to.
///
/// Rows are kept built instead of derived per frame, because wrapping and find
/// both walk them and a setter has to answer whether anything changed. They are
/// rebuilt from the patch whenever an input moves, never patched in place, so a
/// layout change cannot leave a piece of the previous one behind.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiffView {
    options: DiffOptions,
    /// Counts every request, so a response to an earlier request for the very
    /// same patch is still recognised as stale.
    sequence: u64,
    target: Option<DiffTarget>,
    pending: Option<PatchRequest>,
    /// Git answered for the target on screen, so asking again is pointless.
    settled: bool,
    patch: Option<FilePatch>,
    binary: bool,
    truncated: bool,
    sizes: (Option<u64>, Option<u64>),
    /// `PatchText::fingerprint()` of the patch on screen: what a line selection
    /// hands back so Git can tell the file changed since. `None` while nothing
    /// is shown or the patch could not be read.
    fingerprint: Option<u64>,
    failure: Option<String>,
    rows: Vec<DiffRow>,
    /// First row of every hunk, which is its header row.
    hunk_rows: Vec<usize>,
    /// Column budget for wrapping; `None` leaves every line whole.
    wrap_width: Option<usize>,
    find: FindState,
    /// First visible row per file of the comparison on screen.
    scrolls: HashMap<ScrollKey, usize>,
}

impl DiffView {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn options(&self) -> DiffOptions {
        self.options
    }

    /// The context Git was asked for, which is the one a line selection has to
    /// name so the patch is regenerated exactly as it was shown.
    pub fn context(&self) -> PatchContext {
        self.options.context
    }

    /// Fingerprint of the patch on screen, for the selection to hand back;
    /// `None` while nothing is shown or the patch could not be read, and then no
    /// line can be selected.
    pub fn fingerprint(&self) -> Option<u64> {
        self.fingerprint
    }

    /// Changing context or whitespace asks Git again; the rest only rebuilds
    /// rows.
    pub fn set_options(&mut self, options: DiffOptions) -> Option<PatchRequest> {
        let reasks = options.context != self.options.context
            || options.ignore_space != self.options.ignore_space;
        let rebuilds = options.layout != self.options.layout
            || options.wrap != self.options.wrap
            || options.inline_highlight != self.options.inline_highlight
            || options.syntax != self.options.syntax;
        self.options = options;
        if !reasks {
            if rebuilds {
                self.rebuild();
            }
            return None;
        }
        // Git is asked again, so the rows on screen describe other settings.
        self.reset_patch();
        self.begin()
    }

    pub fn target(&self) -> Option<&DiffTarget> {
        self.target.as_ref()
    }

    /// The patch on screen and its facts.
    #[cfg(test)]
    pub fn patch(&self) -> Option<&FilePatch> {
        self.patch.as_ref()
    }

    /// The modes of the two ends when the change is one of mode: old before
    /// new, only when both exist and differ.
    pub fn mode_change(&self) -> Option<(u32, u32)> {
        let patch = self.patch.as_ref()?;
        let (old, new) = (patch.header.old_mode?, patch.header.new_mode?);
        (old != new).then_some((old, new))
    }

    /// Whether either end's mode says the file is a symlink.
    pub fn is_symlink(&self) -> bool {
        self.either_mode_is(0o120000)
    }

    /// Whether either end's mode says the file is a submodule.
    pub fn is_gitlink(&self) -> bool {
        self.either_mode_is(0o160000)
    }

    fn either_mode_is(&self, mode: u32) -> bool {
        self.patch.as_ref().is_some_and(|patch| {
            patch.header.old_mode == Some(mode) || patch.header.new_mode == Some(mode)
        })
    }

    /// Rename or copy similarity, when the header carries one.
    pub fn similarity(&self) -> Option<u8> {
        self.patch
            .as_ref()
            .and_then(|patch| patch.header.similarity)
    }

    /// Which sides of the patch on screen end without a trailing newline.
    pub fn no_newline(&self) -> NoNewline {
        self.patch
            .as_ref()
            .map_or(NoNewline::default(), |patch| NoNewline {
                old: patch.no_newline.old,
                new: patch.no_newline.new,
            })
    }

    /// Whether the patch says what happened to the file but shows no content:
    /// a pure mode change or rename.
    pub fn header_only(&self) -> bool {
        self.patch
            .as_ref()
            .is_some_and(|patch| patch.hunks.is_empty())
    }

    pub fn binary(&self) -> bool {
        self.binary
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn sizes(&self) -> (Option<u64>, Option<u64>) {
        self.sizes
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Whether the patch on screen is still on its way.
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn rows(&self) -> &[DiffRow] {
        &self.rows
    }

    /// The hunks of the patch on screen.
    pub fn hunks(&self) -> &[DiffHunk] {
        self.patch.as_ref().map_or(&[], |patch| &patch.hunks)
    }

    /// First row of hunk `index` (its header row), when shown.
    pub fn hunk_row(&self, index: usize) -> Option<usize> {
        self.hunk_rows.get(index).copied()
    }

    /// The hunk after the one containing `row`, and where it starts.
    pub fn next_hunk(&self, row: usize) -> Option<(usize, usize)> {
        let next = self.hunk_at(row)? + 1;
        Some((next, *self.hunk_rows.get(next)?))
    }

    /// The hunk before the one containing `row`, and where it starts.
    pub fn prev_hunk(&self, row: usize) -> Option<(usize, usize)> {
        let previous = self.hunk_at(row)?.checked_sub(1)?;
        Some((previous, *self.hunk_rows.get(previous)?))
    }

    /// Shows `entry` between `base` and `target`. A change of ends forgets the
    /// scroll memory; returns the request to run, or `None` when that very patch
    /// is already in flight or on screen.
    pub fn show(
        &mut self,
        base: DiffEnd,
        target: DiffEnd,
        entry: FileEntry,
    ) -> Option<PatchRequest> {
        let ends_moved = self
            .target
            .as_ref()
            .is_some_and(|current| current.base != base || current.target != target);
        let next = DiffTarget {
            base,
            target,
            entry,
        };
        if self.target.as_ref() == Some(&next) && (self.pending.is_some() || self.settled) {
            return None;
        }
        if self.target.as_ref() != Some(&next) {
            self.target = Some(next);
            self.reset_patch();
            // Scroll positions belong to one comparison: the same file between
            // other ends is another patch, at another place.
            if ends_moved {
                self.scrolls.clear();
            }
        }
        self.begin()
    }

    /// Re-asks for the patch after a failure; `None` while a request is already
    /// in flight or nothing is shown.
    pub fn retry(&mut self) -> Option<PatchRequest> {
        if self.pending.is_some() {
            return None;
        }
        self.begin()
    }

    /// Returns whether the response was applied; one to a superseded request is
    /// dropped, as is one for a file that is no longer on screen.
    pub fn apply(
        &mut self,
        request: &PatchRequest,
        outcome: Result<PatchText, GitFailure>,
    ) -> bool {
        if self.pending.as_ref() != Some(request) {
            return false;
        }
        self.pending = None;
        match outcome {
            Ok(text) => {
                self.binary = text.binary;
                self.truncated = text.truncated;
                self.sizes = (text.old_size, text.new_size);
                self.fingerprint = Some(text.fingerprint());
                // A binary patch carries sizes only, and a path that does not
                // differ prints nothing at all: neither has rows to show.
                self.patch = if text.binary {
                    None
                } else {
                    parse_file_patch(&text.text)
                };
                self.settled = true;
            }
            Err(failure) => {
                self.failure = Some(sanitize_failure(&failure.stderr));
                self.patch = None;
                self.fingerprint = None;
            }
        }
        self.rebuild();
        true
    }

    pub fn clear(&mut self) {
        self.target = None;
        self.reset_patch();
        self.scrolls.clear();
        self.find = FindState::default();
    }

    /// Column budget for wrapping (`None` = no wrap); rows are rebuilt when it
    /// changes, which is what this reports.
    pub fn set_wrap_width(&mut self, columns: Option<usize>) -> bool {
        if self.wrap_width == columns {
            return false;
        }
        self.wrap_width = columns;
        self.rebuild()
    }

    pub fn wrap_width(&self) -> Option<usize> {
        self.wrap_width
    }

    pub fn find(&self) -> &FindState {
        &self.find
    }

    /// Narrows the rows to those containing `query`, ignoring case, and returns
    /// how many matches there are. Recomputed for every file shown while the
    /// query stays.
    pub fn set_find(&mut self, query: &str) -> usize {
        self.find.query = query.to_string();
        self.refresh_find();
        self.find.matches.len()
    }

    /// Row of the next match, wrapping around; `None` without matches.
    pub fn find_next(&mut self) -> Option<usize> {
        let count = self.find.matches.len();
        if count == 0 {
            return None;
        }
        let next = match self.find.current {
            Some(current) => (current + 1) % count,
            None => 0,
        };
        self.find.current = Some(next);
        Some(self.find.matches[next].0)
    }

    /// Row of the previous match, wrapping around; `None` without matches.
    pub fn find_prev(&mut self) -> Option<usize> {
        let count = self.find.matches.len();
        if count == 0 {
            return None;
        }
        let previous = match self.find.current {
            Some(current) => (current + count - 1) % count,
            None => count - 1,
        };
        self.find.current = Some(previous);
        Some(self.find.matches[previous].0)
    }

    /// Remembers the first visible row for `target`, which may be the file the
    /// viewer has just left: the offset on screen still belongs to it. Only
    /// the ends on screen are remembered for, because the map is dropped when
    /// they move.
    pub fn remember_scroll_for(&mut self, target: &DiffTarget, row: usize) {
        let Some(current) = self.target.as_ref() else {
            return;
        };
        if current.base != target.base || current.target != target.target {
            return;
        }
        self.scrolls.insert(scroll_key(target), row);
    }

    /// The row the viewer was scrolled to next time this file is shown between
    /// the ends it was remembered for.
    pub fn scroll_for(&self, target: &DiffTarget) -> Option<usize> {
        let current = self.target.as_ref()?;
        if current.base != target.base || current.target != target.target {
            return None;
        }
        self.scrolls.get(&scroll_key(target)).copied()
    }

    /// Describes the patch to run for the file on screen; `None` without one or
    /// while a request is already in flight.
    fn begin(&mut self) -> Option<PatchRequest> {
        if self.pending.is_some() {
            return None;
        }
        let target = self.target.clone()?;
        self.sequence += 1;
        let request = PatchRequest {
            sequence: self.sequence,
            target,
            context: self.options.context,
            ignore_space: self.options.ignore_space,
        };
        self.pending = Some(request.clone());
        self.failure = None;
        self.settled = false;
        Some(request)
    }

    /// Forgets the patch on screen, and the rows and find matches with it.
    fn reset_patch(&mut self) {
        self.pending = None;
        self.patch = None;
        self.binary = false;
        self.truncated = false;
        self.sizes = (None, None);
        self.fingerprint = None;
        self.failure = None;
        self.settled = false;
        self.rebuild();
    }

    /// Builds the rows again and reports whether they changed.
    fn rebuild(&mut self) -> bool {
        let mut rows = self.build();
        self.wrap_rows(&mut rows);
        let hunk_rows = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.header.is_some().then_some(index))
            .collect();
        let changed = rows != self.rows;
        self.rows = rows;
        self.hunk_rows = hunk_rows;
        self.refresh_find();
        changed
    }

    /// The rows of the patch on screen, one hunk at a time and unwrapped.
    fn build(&self) -> Vec<DiffRow> {
        let Some(patch) = &self.patch else {
            return Vec::new();
        };
        let highlight = self.options.inline_highlight;
        let mut rows = Vec::new();
        for (index, hunk) in patch.hunks.iter().enumerate() {
            // A hunk header spans the whole width, in either layout, so it has
            // one cell and no side.
            rows.push(DiffRow {
                hunk: index,
                header: Some(hunk.header.clone()),
                lines: [None, None],
                left: DiffCell {
                    numbers: [None, None],
                    kind: DiffCellKind::Context,
                    text: hunk.header.clone(),
                    inline: Vec::new(),
                    spans: Vec::new(),
                    continuation: false,
                },
                right: None,
            });
            match self.options.layout {
                DiffLayout::Unified => unified_rows(hunk, index, highlight, &mut rows),
                DiffLayout::SideBySide => split_rows(hunk, index, highlight, &mut rows),
            }
        }
        self.color_rows(&mut rows);
        rows
    }

    /// Colours the text of the rows by the file's language. The rows of one
    /// side are fed to the tokenizer as one sequence, so a block comment or a
    /// triple quote opened on an earlier row still colours the later ones; the
    /// two sides of a split row are different files' worth of state, so they
    /// are coloured on their own. A hunk header is not a file line and stays
    /// plain.
    fn color_rows(&self, rows: &mut [DiffRow]) {
        if !self.options.syntax {
            return;
        }
        let Some(language) = self
            .target
            .as_ref()
            .and_then(|target| syntax::language(target.entry.path.as_str()))
        else {
            return;
        };
        let bytes: usize = rows
            .iter()
            .map(|row| row.left.text.len() + row.right.as_ref().map_or(0, |cell| cell.text.len()))
            .sum();
        if rows.len() > SYNTAX_ROW_LIMIT || bytes > SYNTAX_TEXT_LIMIT {
            return;
        }
        match self.options.layout {
            DiffLayout::Unified => {
                let coloured = language.highlight(&line_texts(rows));
                for (row, spans) in line_rows(rows).zip(coloured) {
                    row.left.spans = spans;
                }
            }
            DiffLayout::SideBySide => {
                let old = language.highlight(&line_texts(rows));
                let new = language.highlight(&side_texts(rows));
                for (row, spans) in line_rows(rows).zip(old) {
                    row.left.spans = spans;
                }
                for (cell, spans) in side_cells(rows).zip(new) {
                    cell.spans = spans;
                }
            }
        }
    }

    /// Splits the rows that do not fit the column budget.
    fn wrap_rows(&self, rows: &mut Vec<DiffRow>) {
        let Some(width) = self.wrap_width.filter(|_| self.options.wrap) else {
            return;
        };
        let mut wrapped = Vec::new();
        for row in rows.drain(..) {
            if row.header.is_some() {
                wrapped.push(row);
                continue;
            }
            let hunk = row.hunk;
            // Every piece of a wrapped line is a piece of the same line, so each
            // one names the line the row it came from named.
            let lines = row.lines;
            let left = wrap_cell(&row.left, width);
            let Some(right) = row.right.as_ref() else {
                wrapped.extend(left.into_iter().map(|left| DiffRow {
                    hunk,
                    header: None,
                    lines,
                    left,
                    right: None,
                }));
                continue;
            };
            // The sides are split on their own, so the shorter one is padded
            // with empty continuation cells and the rows stay aligned.
            let (left_kind, right_kind) = (row.left.kind, right.kind);
            let right = wrap_cell(right, width);
            let count = left.len().max(right.len());
            let mut left = left.into_iter();
            let mut right = right.into_iter();
            for _ in 0..count {
                let left_cell = left.next();
                let right_cell = right.next();
                // A padded side shows no line of its own, so it names none.
                let padded = [
                    if left_cell.is_some() { lines[0] } else { None },
                    if right_cell.is_some() { lines[1] } else { None },
                ];
                let left_cell = left_cell.unwrap_or_else(|| pad(left_kind));
                let right_cell = right_cell.unwrap_or_else(|| pad(right_kind));
                wrapped.push(DiffRow {
                    hunk,
                    header: None,
                    lines: padded,
                    left: left_cell,
                    right: Some(right_cell),
                });
            }
        }
        *rows = wrapped;
    }

    /// The change line each cell of the row at `row` shows, as an index into
    /// `hunks()[hunk].lines` for the hunk the row belongs to: the left cell of a
    /// deletion or a modification, the right one of an addition or a
    /// modification, and `None` for a context line, an empty side, a hunk
    /// header or a row past the end. A unified row keeps its line in the left
    /// cell whatever kind it is, so an addition is selected there too.
    pub fn selectable(&self, row: usize) -> [Option<usize>; 2] {
        let Some(row) = self.rows.get(row) else {
            return [None, None];
        };
        let left = matches!(
            row.left.kind,
            DiffCellKind::Added | DiffCellKind::Deleted | DiffCellKind::Modified
        )
        .then_some(row.lines[0])
        .flatten();
        let right = matches!(
            row.right.as_ref().map(|cell| cell.kind),
            Some(DiffCellKind::Added | DiffCellKind::Modified)
        )
        .then_some(row.lines[1])
        .flatten();
        [left, right]
    }

    /// Hunk the row at `row` belongs to; a row past the end counts as the last
    /// one, so a stale scroll position still navigates.
    fn hunk_at(&self, row: usize) -> Option<usize> {
        let last = self.rows.len().saturating_sub(1);
        self.rows.get(row.min(last)).map(|row| row.hunk)
    }

    /// Matches of the query over the rows on screen, left cell before right.
    fn refresh_find(&mut self) {
        let needle = self.find.query.to_lowercase();
        let mut matches = Vec::new();
        if !needle.is_empty() {
            for (row, cells) in self.rows.iter().enumerate() {
                let right = cells.right.as_ref().map(|cell| cell.text.as_str());
                for text in [Some(cells.left.text.as_str()), right]
                    .into_iter()
                    .flatten()
                {
                    matches.extend(
                        find_matches(text, &needle)
                            .into_iter()
                            .map(|(start, end)| (row, start, end)),
                    );
                }
            }
        }
        self.find.current = (!matches.is_empty()).then_some(0);
        self.find.matches = matches;
    }
}

/// Sum of row text bytes above which the rows are not coloured: the tokenizer
/// walks every byte of every rebuild, and a patch this large has no colours
/// worth the wait.
const SYNTAX_TEXT_LIMIT: usize = 256 * 1024;
/// Rows above which the rows are not coloured.
const SYNTAX_ROW_LIMIT: usize = 5000;

/// The text of the left cell of every line row, hunk headers left out: the
/// lines of one side in row order.
fn line_texts(rows: &[DiffRow]) -> Vec<&str> {
    rows.iter()
        .filter(|row| row.header.is_none())
        .map(|row| row.left.text.as_str())
        .collect()
}

/// The text of the right cell of every line row that has one.
fn side_texts(rows: &[DiffRow]) -> Vec<&str> {
    rows.iter()
        .filter(|row| row.header.is_none())
        .filter_map(|row| row.right.as_ref().map(|cell| cell.text.as_str()))
        .collect()
}

/// Every line row, hunk headers left out.
fn line_rows(rows: &mut [DiffRow]) -> impl Iterator<Item = &mut DiffRow> {
    rows.iter_mut().filter(|row| row.header.is_none())
}

/// The right cell of every line row that has one, hunk headers left out.
fn side_cells(rows: &mut [DiffRow]) -> impl Iterator<Item = &mut DiffCell> {
    rows.iter_mut()
        .filter(|row| row.header.is_none())
        .filter_map(|row| row.right.as_mut())
}

/// Appends one row per line of `hunk`: context carries both line numbers, a
/// deletion the old one and an addition the new one.
fn unified_rows(hunk: &DiffHunk, index: usize, highlight: bool, rows: &mut Vec<DiffRow>) {
    let texts: Vec<String> = hunk.lines.iter().map(|line| prepare(&line.text)).collect();
    let spans = inline_spans(hunk, &texts, highlight);
    for (line_index, ((line, text), inline)) in hunk.lines.iter().zip(texts).zip(spans).enumerate()
    {
        rows.push(DiffRow {
            hunk: index,
            header: None,
            lines: [Some(line_index), None],
            left: DiffCell {
                numbers: [line.old_line_no, line.new_line_no],
                kind: match line.kind {
                    DiffLineKind::Addition => DiffCellKind::Added,
                    DiffLineKind::Deletion => DiffCellKind::Deleted,
                    DiffLineKind::Context | DiffLineKind::Metadata => DiffCellKind::Context,
                },
                text,
                inline,
                spans: Vec::new(),
                continuation: false,
            },
            right: None,
        });
    }
}

/// Appends the aligned rows of `hunk`, one cell per side.
fn split_rows(hunk: &DiffHunk, index: usize, highlight: bool, rows: &mut Vec<DiffRow>) {
    for paired in side_by_side_rows(hunk) {
        let mut left = split_cell(
            paired.left_line_no,
            paired.left_kind,
            paired.left_text.as_deref(),
            0,
        );
        let mut right = split_cell(
            paired.right_line_no,
            paired.right_kind,
            paired.right_text.as_deref(),
            1,
        );
        if highlight && paired.left_kind == DiffCellKind::Modified {
            let changes = inline_changes(&left.text, &right.text);
            left.inline = changes.old;
            right.inline = changes.new;
        }
        rows.push(DiffRow {
            hunk: index,
            header: None,
            lines: [paired.left_index, paired.right_index],
            left,
            right: Some(right),
        });
    }
}

/// One side of a split row, `side` being `0` for the old file and `1` for the
/// new one; an empty side carries no text at all.
fn split_cell(
    number: Option<u32>,
    kind: DiffCellKind,
    text: Option<&str>,
    side: usize,
) -> DiffCell {
    let mut numbers = [None, None];
    numbers[side] = number;
    DiffCell {
        numbers,
        kind,
        text: text.map_or_else(String::new, prepare),
        inline: Vec::new(),
        spans: Vec::new(),
        continuation: false,
    }
}

/// Byte ranges of the changed part of every line of `hunk`: a run of deletions
/// followed by a run of additions is paired by position, the way
/// [`side_by_side_rows`] pairs them, and a line without a partner on the other
/// side is left alone.
fn inline_spans(hunk: &DiffHunk, texts: &[String], highlight: bool) -> Vec<Vec<(usize, usize)>> {
    let mut spans = vec![Vec::new(); hunk.lines.len()];
    if !highlight {
        return spans;
    }
    let mut index = 0;
    while index < hunk.lines.len() {
        if hunk.lines[index].kind != DiffLineKind::Deletion {
            index += 1;
            continue;
        }
        let delete_start = index;
        while hunk
            .lines
            .get(index)
            .is_some_and(|line| line.kind == DiffLineKind::Deletion)
        {
            index += 1;
        }
        let add_start = index;
        while hunk
            .lines
            .get(index)
            .is_some_and(|line| line.kind == DiffLineKind::Addition)
        {
            index += 1;
        }
        for pair in 0..(add_start - delete_start).max(index - add_start) {
            let (left, right) = (delete_start + pair, add_start + pair);
            if left < add_start && right < index {
                let changes = inline_changes(&texts[left], &texts[right]);
                spans[left] = changes.old;
                spans[right] = changes.new;
            }
        }
    }
    spans
}

/// The pieces of a wrapped cell: the first keeps the line numbers, the rest are
/// continuations of them.
fn wrap_cell(cell: &DiffCell, width: usize) -> Vec<DiffCell> {
    wrap_ranges(&cell.text, width)
        .into_iter()
        .enumerate()
        .map(|(piece, (start, end))| DiffCell {
            numbers: if piece == 0 {
                cell.numbers
            } else {
                [None, None]
            },
            kind: cell.kind,
            text: cell.text[start..end].to_string(),
            // A span that crosses the cut is clipped to the piece it lands in.
            // `then`, not `then_some`: the subtraction is only safe once the
            // range is known to reach into the piece.
            inline: cell
                .inline
                .iter()
                .filter_map(|&(from, to)| {
                    let (from, to) = (from.max(start), to.min(end));
                    (from < to).then(|| (from - start, to - start))
                })
                .collect(),
            // The syntax spans clip the same way, so a coloured run keeps its
            // colour on both sides of the cut.
            spans: cell
                .spans
                .iter()
                .filter_map(|span| {
                    let (from, to) = (span.start.max(start), span.end.min(end));
                    (from < to).then(|| syntax::Span {
                        start: from - start,
                        end: to - start,
                        scope: span.scope,
                    })
                })
                .collect(),
            continuation: piece > 0,
        })
        .collect()
}

/// The empty continuation a padded side of a wrapped split row is filled with.
fn pad(kind: DiffCellKind) -> DiffCell {
    DiffCell {
        numbers: [None, None],
        kind,
        text: String::new(),
        inline: Vec::new(),
        spans: Vec::new(),
        continuation: true,
    }
}

/// Byte ranges of the pieces of `text`, each at most `width` columns wide: at
/// the last space before the limit when there is one, and hard in the middle of
/// a token that is too long on its own.
fn wrap_ranges(text: &str, width: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut columns = 0;
    let mut break_at = None;
    for (index, character) in text.char_indices() {
        let wide = columns_of(character);
        if columns + wide > width && index > start {
            let end = break_at.filter(|end| *end > start).unwrap_or(index);
            ranges.push((start, end));
            start = end;
            columns = columns_of_text(&text[start..index]);
            break_at = None;
        }
        columns += wide;
        if character == ' ' {
            break_at = Some(index + 1);
        }
    }
    // An empty line still takes a row of its own.
    if start < text.len() || ranges.is_empty() {
        ranges.push((start, text.len()));
    }
    ranges
}

fn columns_of_text(text: &str) -> usize {
    text.chars().map(columns_of).sum()
}

/// Columns a character occupies: two for the full-width scripts.
fn columns_of(character: char) -> usize {
    if is_wide(character) { 2 } else { 1 }
}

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

/// Tabs become four spaces and a trailing `\r` goes, so a cell holds what the
/// renderer draws and every byte range points into it.
fn prepare(text: &str) -> String {
    text.strip_suffix('\r')
        .unwrap_or(text)
        .replace('\t', "    ")
}

/// Byte ranges of `needle` in `text`, matched ignoring case. The ranges index
/// into `text` itself, so lower-casing never shifts them.
fn find_matches(text: &str, needle: &str) -> Vec<(usize, usize)> {
    let lower = text.to_lowercase();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(index) = lower[from..].find(needle) {
        let end = from + index + needle.len();
        found.push((
            original_offset(text, &lower, end - needle.len()),
            original_offset(text, &lower, end),
        ));
        from = end;
    }
    found
}

/// Maps a byte offset of `lower` back into `text`, for the scripts whose
/// lower-case form is not as long.
fn original_offset(text: &str, lower: &str, offset: usize) -> usize {
    if text.len() == lower.len() {
        return offset;
    }
    let mut passed = 0;
    for (index, character) in text.char_indices() {
        if passed >= offset {
            return index;
        }
        passed += character.to_lowercase().map(char::len_utf8).sum::<usize>();
    }
    text.len()
}

/// The file a scroll position belongs to.
fn scroll_key(target: &DiffTarget) -> ScrollKey {
    (target.entry.path.clone(), target.entry.old_path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::CommitHash;
    use pitui_git::desktop::ChangeKind;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    fn commit() -> DiffEnd {
        DiffEnd::Commit(CommitHash(HASH.to_string()))
    }

    fn entry(path: &str) -> FileEntry {
        FileEntry {
            path: GitPath::from(path),
            old_path: None,
            kind: ChangeKind::Modified,
        }
    }

    /// Joins patch lines the way Git prints them: newline separated, with a
    /// trailing newline.
    fn patch(lines: &[&str]) -> String {
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }

    /// A modification of `src/main.rs`: one hunk, four lines around a change.
    fn modification() -> String {
        patch(&[
            "diff --git a/src/main.rs b/src/main.rs",
            "index 1234567..89abcde 100644",
            "--- a/src/main.rs",
            "+++ b/src/main.rs",
            "@@ -1,3 +1,3 @@ fn main()",
            " fn main() {",
            "-    let x = 1;",
            "+    let x = 2;",
            " }",
        ])
    }

    /// Two hunks: three lines, then a change on its own.
    fn two_hunks() -> String {
        patch(&[
            "diff --git a/x.rs b/x.rs",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1,2 +1,2 @@",
            " a",
            "-b",
            "+B",
            "@@ -10 +10 @@",
            "-d",
            "+D",
        ])
    }

    fn ok(text: &str) -> Result<PatchText, GitFailure> {
        Ok(PatchText {
            text: text.to_string(),
            binary: false,
            truncated: false,
            old_size: None,
            new_size: None,
        })
    }

    fn failed() -> Result<PatchText, GitFailure> {
        Err(GitFailure::new("git diff", "fatal: bad revision"))
    }

    /// Shows `path` between two commits and answers the request with `text`.
    fn shown(view: &mut DiffView, path: &str, text: &str) -> PatchRequest {
        let request = view
            .show(commit(), commit(), entry(path))
            .expect("a request");
        assert!(
            view.apply(&request, ok(text)),
            "the current request applies"
        );
        request
    }

    /// The left text of every row, hunk headers included.
    fn texts(view: &DiffView) -> Vec<String> {
        view.rows()
            .iter()
            .map(|row| row.left.text.clone())
            .collect()
    }

    /// The `(left, right)` texts of every row, for the side-by-side layout.
    fn sides(view: &DiffView) -> Vec<(String, String)> {
        view.rows()
            .iter()
            .map(|row| {
                (
                    row.left.text.clone(),
                    row.right
                        .as_ref()
                        .map(|cell| cell.text.clone())
                        .unwrap_or_default(),
                )
            })
            .collect()
    }

    /// A syntax span, which the assertions of the colours read better with.
    fn span(start: usize, end: usize, scope: syntax::Scope) -> syntax::Span {
        syntax::Span { start, end, scope }
    }

    fn side_by_side(view: &mut DiffView) {
        let options = view.options();
        view.set_options(DiffOptions {
            layout: DiffLayout::SideBySide,
            ..options
        });
    }

    #[test]
    fn a_new_viewer_is_unified_wraps_and_has_nothing_on_screen() {
        let mut view = DiffView::new();
        assert_eq!(view.options().layout, DiffLayout::Unified);
        assert_eq!(view.options().context, PatchContext::Lines(3));
        assert!(!view.options().ignore_space);
        assert!(view.options().wrap);
        assert!(!view.options().show_whitespace);
        assert!(view.options().inline_highlight);
        assert!(view.options().syntax);
        assert_eq!(view.wrap_width(), None);
        assert!(view.rows().is_empty());
        assert!(view.target().is_none());
        assert!(view.patch().is_none());
        assert!(!view.pending());
        assert!(!view.binary());
        assert!(!view.truncated());
        assert_eq!(view.sizes(), (None, None));
        assert_eq!(view.failure(), None);
        assert_eq!(view.find().query, "");

        // Nothing is shown, so there is nothing to ask for.
        assert!(view.set_options(DiffOptions::default()).is_none());
        assert!(view.retry().is_none());
        assert!(!view.set_wrap_width(Some(40)), "no rows to wrap");
    }

    #[test]
    fn a_patch_is_asked_for_once_and_stale_answers_are_dropped() {
        let mut view = DiffView::new();
        let request = view
            .show(commit(), commit(), entry("src/main.rs"))
            .expect("a request");
        assert_eq!(request.sequence, 1);
        assert_eq!(request.target.base, commit());
        assert_eq!(request.target.entry, entry("src/main.rs"));
        assert_eq!(request.context, PatchContext::Lines(3));
        assert!(!request.ignore_space);
        assert!(view.pending());
        assert!(view.rows().is_empty());
        assert!(
            view.show(commit(), commit(), entry("src/main.rs"))
                .is_none(),
            "that very patch is already in flight"
        );

        let stale = PatchRequest {
            sequence: 0,
            ..request.clone()
        };
        assert!(!view.apply(&stale, ok(&modification())));
        assert!(view.pending(), "a stale answer retires nothing");
        assert!(view.patch().is_none());

        assert!(view.apply(&request, ok(&modification())));
        assert!(!view.pending());
        assert!(view.patch().is_some());
        assert!(!view.rows().is_empty());
        assert_eq!(view.target(), Some(&request.target));
        assert!(
            view.show(commit(), commit(), entry("src/main.rs"))
                .is_none(),
            "that very patch is already on screen"
        );
    }

    #[test]
    fn unified_rows_carry_the_numbers_of_their_line() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        let rows = view.rows();
        assert_eq!(rows.len(), 5, "a header row and four lines");
        assert_eq!(rows[0].header.as_deref(), Some("@@ -1,3 +1,3 @@ fn main()"));
        assert_eq!(rows[0].left.numbers, [None, None]);
        assert_eq!(
            (rows[1].left.numbers, rows[1].left.kind),
            ([Some(1), Some(1)], DiffCellKind::Context)
        );
        assert_eq!(
            (rows[2].left.numbers, rows[2].left.kind),
            ([Some(2), None], DiffCellKind::Deleted)
        );
        assert_eq!(
            (rows[3].left.numbers, rows[3].left.kind),
            ([None, Some(2)], DiffCellKind::Added)
        );
        assert_eq!(
            (rows[4].left.numbers, rows[4].left.kind),
            ([Some(3), Some(3)], DiffCellKind::Context)
        );
        assert!(rows.iter().all(|row| row.right.is_none()));
        assert!(rows.iter().all(|row| !row.left.continuation));
    }

    #[test]
    fn every_hunk_opens_with_its_own_header_row() {
        let mut view = DiffView::new();
        shown(&mut view, "x.rs", &two_hunks());
        let rows = view.rows();
        assert_eq!(rows.len(), 7);
        assert_eq!(
            (rows[0].hunk, rows[0].header.as_deref()),
            (0, Some("@@ -1,2 +1,2 @@"))
        );
        assert_eq!(
            (rows[4].hunk, rows[4].header.as_deref()),
            (1, Some("@@ -10 +10 @@"))
        );
        assert_eq!((rows[1].hunk, rows[3].hunk), (0, 0));
        assert_eq!((rows[5].hunk, rows[6].hunk), (1, 1));
        assert_eq!(view.hunks().len(), 2);
    }

    #[test]
    fn carriage_returns_go_and_tabs_become_four_spaces() {
        let text = concat!(
            "diff --git a/crlf.txt b/crlf.txt\n",
            "--- a/crlf.txt\n",
            "+++ b/crlf.txt\n",
            "@@ -1,2 +1,2 @@\n",
            " \tkeep\r\n",
            "-old\r\n",
            "+new\r\n",
        );
        let mut view = DiffView::new();
        shown(&mut view, "crlf.txt", text);
        assert_eq!(texts(&view), ["@@ -1,2 +1,2 @@", "    keep", "old", "new"]);
    }

    #[test]
    fn side_by_side_pairs_a_change_and_numbers_each_side() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        side_by_side(&mut view);
        let rows = view.rows();
        assert_eq!(rows.len(), 4, "a header row and three pairs");
        assert!(rows[0].right.is_none(), "the header spans both sides");
        let context = &rows[1];
        assert_eq!(
            (context.left.numbers, context.left.kind),
            ([Some(1), None], DiffCellKind::Context)
        );
        assert_eq!(
            (
                context.right.as_ref().unwrap().numbers,
                context.right.as_ref().unwrap().kind
            ),
            ([None, Some(1)], DiffCellKind::Context)
        );
        let paired = &rows[2];
        assert_eq!(
            (paired.left.numbers, paired.left.kind),
            ([Some(2), None], DiffCellKind::Modified)
        );
        assert_eq!(
            (
                paired.right.as_ref().unwrap().numbers,
                paired.right.as_ref().unwrap().kind
            ),
            ([None, Some(2)], DiffCellKind::Modified)
        );
        assert_eq!(
            sides(&view)[2],
            ("    let x = 1;".to_string(), "    let x = 2;".to_string())
        );
    }

    #[test]
    fn an_unpaired_deletion_leaves_the_other_side_empty() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1,2 +1 @@",
            "-one",
            "-two",
            "+ONE",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        side_by_side(&mut view);
        let rows = view.rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            (rows[1].left.kind, rows[1].right.as_ref().unwrap().kind),
            (DiffCellKind::Modified, DiffCellKind::Modified)
        );
        assert_eq!(
            (
                rows[2].left.numbers,
                rows[2].left.kind,
                rows[2].left.text.as_str()
            ),
            ([Some(2), None], DiffCellKind::Deleted, "two")
        );
        let empty = rows[2].right.as_ref().unwrap();
        assert_eq!(
            (empty.numbers, empty.kind, empty.text.as_str()),
            ([None, None], DiffCellKind::Empty, "")
        );
    }

    #[test]
    fn a_modified_pair_carries_the_spans_of_the_changed_words() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        side_by_side(&mut view);
        let paired = &view.rows()[2];
        assert_eq!(paired.left.inline, vec![(12, 13)]);
        assert_eq!(paired.right.as_ref().unwrap().inline, vec![(12, 13)]);
        assert_eq!(&paired.left.text[12..13], "1");
        assert_eq!(&paired.right.as_ref().unwrap().text[12..13], "2");
        // A context line has nothing to highlight.
        assert!(view.rows()[1].left.inline.is_empty());
    }

    #[test]
    fn unified_rows_highlight_a_deletion_and_its_addition() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        assert_eq!(view.rows()[2].left.inline, vec![(12, 13)]);
        assert_eq!(view.rows()[3].left.inline, vec![(12, 13)]);
        assert!(view.rows()[1].left.inline.is_empty());
        assert!(view.rows()[4].left.inline.is_empty());
    }

    #[test]
    fn inline_highlighting_can_be_switched_off() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        let highlighted = view.rows().to_vec();
        assert!(!highlighted[2].left.inline.is_empty());

        let options = view.options();
        assert!(
            view.set_options(DiffOptions {
                inline_highlight: false,
                ..options
            })
            .is_none(),
            "Git is not asked again"
        );
        assert!(view.rows().iter().all(|row| row.left.inline.is_empty()));
        let unhighlighted = view.rows().to_vec();
        assert_eq!(
            texts(&view),
            highlighted
                .iter()
                .map(|row| row.left.text.clone())
                .collect::<Vec<_>>(),
            "the lines themselves stay"
        );
        assert_ne!(view.rows(), highlighted);
        assert_eq!(unhighlighted[2].left.kind, DiffCellKind::Deleted);
    }

    #[test]
    fn a_rust_file_colours_its_rows_by_the_language() {
        let text = patch(&[
            "diff --git a/src/main.rs b/src/main.rs",
            "index 1234567..89abcde 100644",
            "--- a/src/main.rs",
            "+++ b/src/main.rs",
            "@@ -1,3 +1,3 @@ fn main()",
            " fn main() {",
            "-    let x = 1;",
            "+    let s = \"hi\"; // note",
            " }",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &text);
        let rows = view.rows();
        assert!(view.options().syntax);
        assert!(rows[0].left.spans.is_empty(), "the hunk header stays plain");
        // `fn` opens the context line as a keyword.
        assert_eq!(
            rows[1].left.spans.first(),
            Some(&span(0, 2, syntax::Scope::Keyword))
        );
        assert_eq!(
            rows[2].left.spans,
            [
                span(4, 7, syntax::Scope::Keyword),
                span(12, 13, syntax::Scope::Number)
            ]
        );
        assert_eq!(
            rows[3].left.spans,
            [
                span(4, 7, syntax::Scope::Keyword),
                span(12, 16, syntax::Scope::String),
                span(18, 25, syntax::Scope::Comment)
            ]
        );
    }

    #[test]
    fn side_by_side_colours_each_side_as_its_own_file() {
        let text = patch(&[
            "diff --git a/x.rs b/x.rs",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1,2 +1,2 @@",
            "-/* open",
            "+let done = 1;",
            " still comment",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.rs", &text);
        side_by_side(&mut view);
        let rows = view.rows();
        assert_eq!(rows.len(), 3);
        // The left side is still inside the comment its first line opened.
        assert_eq!(rows[2].left.spans, [span(0, 13, syntax::Scope::Comment)]);
        // The right side never was, and its change reads as Rust.
        assert!(rows[2].right.as_ref().unwrap().spans.is_empty());
        assert_eq!(
            rows[1].right.as_ref().unwrap().spans.first(),
            Some(&span(0, 3, syntax::Scope::Keyword))
        );
    }

    #[test]
    fn an_unknown_language_leaves_the_rows_plain() {
        let mut view = DiffView::new();
        shown(&mut view, "notes.unknown", &modification());
        assert!(view.rows().iter().all(|row| row.left.spans.is_empty()));
    }

    #[test]
    fn turning_syntax_off_rebuilds_the_rows_without_asking_git() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        assert!(!view.rows()[1].left.spans.is_empty());

        let options = view.options();
        assert!(
            view.set_options(DiffOptions {
                syntax: false,
                ..options
            })
            .is_none(),
            "Git is not asked again"
        );
        assert!(!view.options().syntax);
        assert!(view.rows().iter().all(|row| row.left.spans.is_empty()));
        assert_eq!(texts(&view)[1], "fn main() {", "the lines themselves stay");
    }

    #[test]
    fn an_oversized_patch_is_not_coloured() {
        let mut view = DiffView::new();

        // One row past the limit: 5001 additions and their header.
        let mut text = patch(&[
            "diff --git a/big.rs b/big.rs",
            "--- a/big.rs",
            "+++ b/big.rs",
            "@@ -0,0 +5001 @@",
        ]);
        text.extend((0..5001).map(|index| format!("+let x{index} = {index};\n")));
        shown(&mut view, "big.rs", &text);
        assert!(view.rows().len() > 5000);
        assert!(view.rows().iter().all(|row| row.left.spans.is_empty()));

        // Under the row limit but over the byte limit: 300 lines of 1000.
        let long = format!("+{}\n", "a".repeat(1000));
        let text = patch(&[
            "diff --git a/wide.rs b/wide.rs",
            "--- a/wide.rs",
            "+++ b/wide.rs",
            "@@ -0,0 +300 @@",
        ]) + &long.repeat(300);
        shown(&mut view, "wide.rs", &text);
        assert!(view.rows().len() < 5000);
        assert!(view.rows().iter().all(|row| row.left.spans.is_empty()));
    }

    #[test]
    fn wrapping_clips_the_syntax_spans_like_the_inline_ones() {
        let text = patch(&[
            "diff --git a/str.rs b/str.rs",
            "--- a/str.rs",
            "+++ b/str.rs",
            "@@ -1 +1 @@",
            "+\"aaaaaaaaaaaa\"",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "str.rs", &text);
        assert_eq!(
            view.rows()[1].left.spans,
            [span(0, 14, syntax::Scope::String)],
            "the whole literal is a string"
        );
        view.set_wrap_width(Some(5));
        let spans: Vec<Vec<(usize, usize, syntax::Scope)>> = view
            .rows()
            .iter()
            .skip(1)
            .map(|row| {
                row.left
                    .spans
                    .iter()
                    .map(|span| (span.start, span.end, span.scope))
                    .collect()
            })
            .collect();
        assert_eq!(
            spans,
            [
                vec![(0, 5, syntax::Scope::String)],
                vec![(0, 5, syntax::Scope::String)],
                vec![(0, 4, syntax::Scope::String)],
            ],
            "the string keeps its colour on every piece it reaches"
        );
    }

    #[test]
    fn a_mode_change_reports_its_modes_and_no_content() {
        let text = patch(&[
            "diff --git a/run.sh b/run.sh",
            "old mode 100644",
            "new mode 100755",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "run.sh", &text);
        assert_eq!(view.mode_change(), Some((0o100644, 0o100755)));
        assert!(view.header_only(), "a mode change prints no hunks");
        assert!(view.rows().is_empty());
        assert!(!view.is_symlink());
        assert!(!view.is_gitlink());
        assert_eq!(view.similarity(), None);
        assert_eq!(view.no_newline(), NoNewline::default());
    }

    #[test]
    fn a_new_symlink_is_reported_as_one() {
        let text = patch(&[
            "diff --git a/link b/link",
            "new file mode 120000",
            "index 0000000..5716ca5",
            "--- /dev/null",
            "+++ b/link",
            "@@ -0,0 +1 @@",
            "+../elsewhere/real.txt",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "link", &text);
        assert!(view.is_symlink());
        assert!(!view.is_gitlink());
        assert!(!view.header_only());
        assert_eq!(view.mode_change(), None, "a new file has no old mode");
        assert_eq!(view.similarity(), None);
    }

    #[test]
    fn a_submodule_is_reported_as_one() {
        let text = patch(&[
            "diff --git a/vendor/lib b/vendor/lib",
            "new file mode 160000",
            "index 0000000..abcdef1",
            "--- /dev/null",
            "+++ b/vendor/lib",
            "@@ -0,0 +1 @@",
            "+Subproject commit abcdef1011121314151617181920212223242526",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "vendor/lib", &text);
        assert!(view.is_gitlink());
        assert!(!view.is_symlink());
        assert!(!view.header_only());
    }

    #[test]
    fn a_rename_reports_its_similarity() {
        let text = patch(&[
            "diff --git a/from.txt b/to.txt",
            "similarity index 92%",
            "rename from from.txt",
            "rename to to.txt",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "to.txt", &text);
        assert_eq!(view.similarity(), Some(92));
        assert!(view.header_only());
        assert_eq!(view.mode_change(), None);
    }

    #[test]
    fn a_no_newline_marker_names_the_side_that_lacks_the_newline() {
        let mut view = DiffView::new();
        let after_deletion = patch(&[
            "diff --git a/old.txt b/old.txt",
            "--- a/old.txt",
            "+++ b/old.txt",
            "@@ -1 +1 @@",
            "-old",
            "\\ No newline at end of file",
            "+new",
        ]);
        shown(&mut view, "old.txt", &after_deletion);
        assert_eq!(
            view.no_newline(),
            NoNewline {
                old: true,
                new: false
            }
        );

        let after_addition = patch(&[
            "diff --git a/new.txt b/new.txt",
            "--- a/new.txt",
            "+++ b/new.txt",
            "@@ -1 +1 @@",
            "-old",
            "+new",
            "\\ No newline at end of file",
        ]);
        shown(&mut view, "new.txt", &after_addition);
        assert_eq!(
            view.no_newline(),
            NoNewline {
                old: false,
                new: true
            }
        );

        let after_context = patch(&[
            "diff --git a/same.txt b/same.txt",
            "--- a/same.txt",
            "+++ b/same.txt",
            "@@ -1 +1 @@",
            " same",
            "\\ No newline at end of file",
        ]);
        shown(&mut view, "same.txt", &after_context);
        assert_eq!(
            view.no_newline(),
            NoNewline {
                old: true,
                new: true
            }
        );
    }

    #[test]
    fn wrapping_splits_a_long_line_into_continuation_pieces() {
        let long = "x".repeat(100);
        let mut text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -0,0 +1 @@",
        ]);
        text.push('+');
        text.push_str(&long);
        text.push('\n');
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        assert_eq!(view.rows().len(), 2, "unwrapped: a header and one line");

        assert!(view.set_wrap_width(Some(40)));
        assert!(!view.set_wrap_width(Some(40)), "the same budget twice");
        let rows = view.rows();
        assert_eq!(rows.len(), 4, "a header and three pieces");
        assert!(rows[0].header.is_some(), "headers are never wrapped");
        assert_eq!(
            (rows[1].left.numbers, rows[1].left.continuation),
            ([None, Some(1)], false)
        );
        assert_eq!(
            (rows[2].left.numbers, rows[2].left.continuation),
            ([None, None], true)
        );
        assert!(rows[3].left.continuation);
        assert_eq!(
            rows.iter()
                .skip(1)
                .map(|row| row.left.text.clone())
                .collect::<String>(),
            long,
            "the pieces spell the line again"
        );
        assert!(rows.iter().skip(1).all(|row| row.left.text.len() <= 40));
    }

    #[test]
    fn wide_characters_count_double_when_wrapping() {
        let mut text = patch(&[
            "diff --git a/cjk.txt b/cjk.txt",
            "--- /dev/null",
            "+++ b/cjk.txt",
            "@@ -0,0 +1 @@",
        ]);
        text.push_str("+中文中文中文\n");
        let mut view = DiffView::new();
        shown(&mut view, "cjk.txt", &text);
        view.set_wrap_width(Some(8));
        assert_eq!(
            texts(&view),
            ["@@ -0,0 +1 @@", "中文中文", "中文"],
            "eight columns hold four full-width characters"
        );
    }

    #[test]
    fn wrapping_breaks_at_a_space_and_cuts_a_long_token_short() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- /dev/null",
            "+++ b/x.txt",
            "@@ -0,0 +2 @@",
            "+aaa bbb",
            "+cccccc",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        view.set_wrap_width(Some(5));
        assert_eq!(
            texts(&view),
            [
                "@@ -0,0 +2 @@",
                "aaa ", // the space before the limit
                "bbb",
                "ccccc", // a token with no space is cut where the budget ends
                "c",
            ]
        );
    }

    #[test]
    fn side_by_side_wrapping_pads_the_shorter_side() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +1 @@",
            "-aaaa bbbb cccc",
            "+x",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        side_by_side(&mut view);
        view.set_wrap_width(Some(8));
        let rows = view.rows();
        assert_eq!(rows.len(), 4, "a header and three pieces of the left side");
        assert_eq!(
            sides(&view),
            [
                ("@@ -1 +1 @@".to_string(), String::new()),
                ("aaaa ".to_string(), "x".to_string()),
                ("bbbb ".to_string(), String::new()),
                ("cccc".to_string(), String::new()),
            ]
        );
        let (first, second, third) = (
            rows[1].right.as_ref().unwrap(),
            rows[2].right.as_ref().unwrap(),
            rows[3].right.as_ref().unwrap(),
        );
        assert_eq!(first.numbers, [None, Some(1)]);
        assert!(!first.continuation);
        // The padding keeps the colour of the side it stands for.
        assert_eq!(
            (second.numbers, second.kind, second.continuation),
            ([None, None], DiffCellKind::Modified, true)
        );
        assert_eq!(
            (third.numbers, third.kind, third.continuation),
            ([None, None], DiffCellKind::Modified, true)
        );
        assert_eq!(rows[2].left.numbers, [None, None]);
    }

    #[test]
    fn clearing_the_column_budget_joins_the_pieces_again() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        let whole = view.rows().to_vec();

        assert!(view.set_wrap_width(Some(8)));
        assert!(view.rows().len() > whole.len());
        assert_eq!(view.wrap_width(), Some(8));

        assert!(view.set_wrap_width(None));
        assert_eq!(view.rows(), whole);
    }

    #[test]
    fn wrapping_drops_the_spans_outside_a_piece() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +1 @@",
            "-aaaaaaaaaaaa b",
            "+aaaaaaaaaaaa c",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        view.set_wrap_width(Some(5));
        assert_eq!(
            texts(&view),
            [
                "@@ -1 +1 @@",
                "aaaaa",
                "aaaaa",
                "aa b",
                "aaaaa",
                "aaaaa",
                "aa c",
            ]
        );
        let spans: Vec<Vec<(usize, usize)>> = view
            .rows()
            .iter()
            .skip(1)
            .map(|row| row.left.inline.clone())
            .collect();
        assert_eq!(
            spans,
            [vec![], vec![], vec![(3, 4)], vec![], vec![], vec![(3, 4)],],
            "only the piece holding the changed letter carries a span"
        );
    }

    #[test]
    fn wrapping_clips_a_span_that_crosses_the_cut() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +1 @@",
            "-xxxxxxxxxxxx",
            "+yyyyyyyyyyyy",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        assert_eq!(view.rows()[1].left.inline, vec![(0, 12)], "the whole line");
        view.set_wrap_width(Some(5));
        let spans: Vec<Vec<(usize, usize)>> = view
            .rows()
            .iter()
            .skip(1)
            .map(|row| row.left.inline.clone())
            .collect();
        assert_eq!(
            spans,
            [
                vec![(0, 5)],
                vec![(0, 5)],
                vec![(0, 2)],
                vec![(0, 5)],
                vec![(0, 5)],
                vec![(0, 2)],
            ]
        );
    }

    #[test]
    fn another_context_asks_git_again_and_clears_the_rows() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        assert!(!view.rows().is_empty());

        let options = view.options();
        let request = view
            .set_options(DiffOptions {
                context: PatchContext::WholeFile,
                ..options
            })
            .expect("Git is asked again");
        assert_eq!(request.context, PatchContext::WholeFile);
        assert_eq!(request.sequence, 2);
        assert_eq!(request.target.entry, entry("src/main.rs"));
        assert!(view.pending());
        assert!(
            view.rows().is_empty(),
            "the rows on screen described three lines of context"
        );
        assert!(view.patch().is_none());
        assert_eq!(view.failure(), None);

        assert!(view.apply(&request, ok(&modification())));
        let options = view.options();
        let request = view
            .set_options(DiffOptions {
                ignore_space: true,
                ..options
            })
            .expect("whitespace settings reach Git too");
        assert!(request.ignore_space);
        assert!(view.rows().is_empty());
    }

    #[test]
    fn the_layout_rebuilds_the_rows_without_asking_git() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        let unified = view.rows().to_vec();
        assert_eq!(unified.len(), 5);
        assert!(unified.iter().all(|row| row.right.is_none()));

        side_by_side(&mut view);
        let paired = view.rows();
        assert!(
            paired[1..].iter().all(|row| row.right.is_some()),
            "every line but the header has two sides"
        );
        assert_eq!(paired.len(), 4, "the deletion and the addition share a row");
        assert_eq!(
            sides(&view)[2],
            ("    let x = 1;".to_string(), "    let x = 2;".to_string())
        );
        assert!(!view.pending());
    }

    #[test]
    fn turning_wrap_off_and_on_rebuilds_the_rows_without_asking_git() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        view.set_wrap_width(Some(8));
        let wrapped = view.rows().to_vec();
        assert!(wrapped.len() > 5, "the long lines continue");

        let options = view.options();
        assert!(
            view.set_options(DiffOptions {
                wrap: false,
                ..options
            })
            .is_none()
        );
        assert_eq!(view.rows().len(), 5, "every line is whole again");
        assert!(!view.pending());

        // The budget itself stayed, so wrapping resumes where it left off.
        let options = view.options();
        assert!(
            view.set_options(DiffOptions {
                wrap: true,
                ..options
            })
            .is_none()
        );
        assert_eq!(view.rows(), wrapped);
    }

    #[test]
    fn whitespace_markers_change_no_row() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        let before = view.rows().to_vec();
        let options = view.options();
        assert!(
            view.set_options(DiffOptions {
                show_whitespace: true,
                ..options
            })
            .is_none()
        );
        assert!(view.options().show_whitespace);
        assert_eq!(view.rows(), before);
    }

    #[test]
    fn a_binary_patch_shows_no_rows() {
        let mut view = DiffView::new();
        let request = view
            .show(commit(), commit(), entry("logo.png"))
            .expect("a request");
        let binary = PatchText {
            text: patch(&[
                "diff --git a/logo.png b/logo.png",
                "Binary files a/logo.png and b/logo.png differ",
            ]),
            binary: true,
            truncated: false,
            old_size: Some(2_048),
            new_size: Some(4_096),
        };
        assert!(view.apply(&request, Ok(binary)));
        assert!(view.binary());
        assert!(view.patch().is_none());
        assert!(view.rows().is_empty());
        assert_eq!(view.sizes(), (Some(2_048), Some(4_096)));
        assert_eq!(view.failure(), None);
        assert!(!view.pending());
        assert!(
            view.show(commit(), commit(), entry("logo.png")).is_none(),
            "the answer is on screen"
        );
    }

    #[test]
    fn truncation_and_sizes_travel_with_the_patch() {
        let mut view = DiffView::new();
        let request = view
            .show(commit(), commit(), entry("src/main.rs"))
            .expect("a request");
        let cut = PatchText {
            truncated: true,
            old_size: Some(120),
            new_size: Some(96),
            ..ok(&modification()).expect("text")
        };
        assert!(view.apply(&request, Ok(cut)));
        assert!(view.truncated());
        assert_eq!(view.sizes(), (Some(120), Some(96)));
        assert!(!view.binary());
        assert!(!view.rows().is_empty(), "the prefix that arrived is shown");
    }

    #[test]
    fn a_file_without_a_difference_shows_nothing_and_fails_nothing() {
        let mut view = DiffView::new();
        let request = view
            .show(commit(), commit(), entry("same.txt"))
            .expect("a request");
        assert!(view.apply(&request, ok("")));
        assert!(view.patch().is_none());
        assert!(view.rows().is_empty());
        assert_eq!(view.failure(), None);
        assert!(!view.binary());
        assert!(!view.pending());
        assert!(
            view.show(commit(), commit(), entry("same.txt")).is_none(),
            "Git already answered for it"
        );
    }

    #[test]
    fn a_failed_patch_reports_and_is_asked_for_again() {
        let mut view = DiffView::new();
        let request = view
            .show(commit(), commit(), entry("src/main.rs"))
            .expect("a request");
        assert!(view.apply(
            &request,
            Err(GitFailure::new("git diff", "fatal: bad revision\n  more"))
        ));
        assert_eq!(view.failure(), Some("fatal: bad revision more"));
        assert!(view.patch().is_none());
        assert!(view.rows().is_empty());
        assert!(!view.pending());

        let retry = view.retry().expect("a failed patch is asked for again");
        assert_eq!(retry.sequence, request.sequence + 1);
        assert_eq!(retry.target, request.target);
        assert_eq!(view.failure(), None, "asking clears the banner");
        assert!(view.pending());
        assert!(view.retry().is_none(), "one request at a time");

        assert!(view.apply(&retry, failed()));
        assert_eq!(view.failure(), Some("fatal: bad revision"));
        assert!(
            view.show(commit(), commit(), entry("src/main.rs"))
                .is_some(),
            "selecting the file again tries once more"
        );
    }

    #[test]
    fn an_answer_for_another_file_is_dropped() {
        let mut view = DiffView::new();
        let request = view
            .show(commit(), commit(), entry("src/a.rs"))
            .expect("a request");
        let other = PatchRequest {
            target: DiffTarget {
                entry: entry("src/b.rs"),
                ..request.target.clone()
            },
            ..request.clone()
        };
        assert!(!view.apply(&other, failed()));
        assert_eq!(view.failure(), None);
        assert!(view.pending(), "the request in flight is untouched");

        // The user moves on to another file, so the first answer is stale.
        let next = view
            .show(commit(), commit(), entry("src/b.rs"))
            .expect("a request for the other file");
        assert!(view.rows().is_empty(), "the previous file's rows are gone");
        assert!(!view.apply(&request, ok(&modification())));
        assert!(view.patch().is_none());
        assert!(view.apply(&next, ok(&modification())));
        assert_eq!(
            view.target().map(|target| target.entry.path.as_str()),
            Some("src/b.rs")
        );
    }

    #[test]
    fn find_counts_the_matches_of_the_rows_on_screen() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        assert_eq!(view.set_find("let"), 2);
        assert_eq!(view.find().query, "let");
        assert_eq!(view.find().current, Some(0));
        let rows: Vec<usize> = view.find().matches.iter().map(|m| m.0).collect();
        assert_eq!(rows, [2, 3], "the deletion and the addition");

        // Case does not matter, and an unknown word matches nothing.
        assert_eq!(view.set_find("LET"), 2);
        assert_eq!(view.set_find("nope"), 0);
        assert_eq!(view.find().current, None);
        assert!(view.find().matches.is_empty());
        assert_eq!(view.set_find(""), 0, "an empty query matches nothing");
    }

    #[test]
    fn find_scans_the_left_cell_before_the_right_one() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        side_by_side(&mut view);
        assert_eq!(view.set_find("main"), 3);
        let matches = view.find().matches.clone();
        assert_eq!(
            matches.iter().map(|m| m.0).collect::<Vec<_>>(),
            [0, 1, 1],
            "the hunk header, then the context line on each side"
        );
        assert_eq!(matches[1], (1, 3, 7), "the left cell");
        assert_eq!(matches[2], (1, 3, 7), "the right cell");
    }

    #[test]
    fn find_next_and_find_prev_wrap_around() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        assert_eq!(view.set_find("let"), 2);

        assert_eq!(view.find_next(), Some(3));
        assert_eq!(view.find_next(), Some(2), "around the last match");
        assert_eq!(view.find().current, Some(0));
        assert_eq!(view.find_prev(), Some(3));
        assert_eq!(view.find_prev(), Some(2), "around the first match");

        view.set_find("nope");
        assert_eq!(view.find_next(), None);
        assert_eq!(view.find_prev(), None);
    }

    #[test]
    fn the_find_query_survives_another_file() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        assert_eq!(view.set_find("let"), 2);

        // The rows of the previous file are gone, so are its matches; the query
        // stays for the file that is on its way.
        let request = view
            .show(commit(), commit(), entry("other.rs"))
            .expect("a request");
        assert_eq!(view.find().query, "let");
        assert!(view.find().matches.is_empty());
        assert_eq!(view.find().current, None);

        let once = patch(&[
            "diff --git a/other.rs b/other.rs",
            "--- /dev/null",
            "+++ b/other.rs",
            "@@ -0,0 +1 @@",
            "+let y = 3;",
        ]);
        assert!(view.apply(&request, ok(&once)));
        assert_eq!(view.find().query, "let");
        assert_eq!(view.find().matches.len(), 1);
        assert_eq!(view.find().matches[0], (1, 0, 3));
        assert_eq!(view.find().current, Some(0));
    }

    #[test]
    fn hunk_navigation_steps_over_the_hunks_and_stops_at_the_ends() {
        let mut view = DiffView::new();
        shown(&mut view, "x.rs", &two_hunks());
        assert_eq!(view.hunk_row(0), Some(0));
        assert_eq!(view.hunk_row(1), Some(4));
        assert_eq!(view.hunk_row(2), None, "there is no third hunk");

        assert_eq!(view.next_hunk(0), Some((1, 4)));
        assert_eq!(view.next_hunk(2), Some((1, 4)), "from inside the hunk");
        assert_eq!(view.next_hunk(4), None, "the last hunk");
        assert_eq!(view.prev_hunk(5), Some((0, 0)));
        assert_eq!(view.prev_hunk(4), Some((0, 0)));
        assert_eq!(view.prev_hunk(0), None, "the first hunk");
        assert_eq!(view.next_hunk(9), None, "a row past the end");
    }

    #[test]
    fn hunk_navigation_follows_the_wrapped_rows() {
        let text = patch(&[
            "diff --git a/x.rs b/x.rs",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1 +1 @@",
            "-aaaaaaaaaa",
            "+bbbbbbbbbb",
            "@@ -9 +9 @@",
            "-cccccccccc",
            "+dddddddddd",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.rs", &text);
        assert_eq!(view.hunk_row(1), Some(3));

        view.set_wrap_width(Some(2));
        assert_eq!(view.hunk_row(0), Some(0));
        assert_eq!(view.hunk_row(1), Some(11), "five pieces per line");
        assert_eq!(view.next_hunk(0), Some((1, 11)));
        assert_eq!(view.prev_hunk(11), Some((0, 0)));
    }

    #[test]
    fn the_scroll_position_is_remembered_per_file_and_dies_with_the_comparison() {
        let mut view = DiffView::new();
        shown(&mut view, "src/a.rs", &modification());
        let first = view.target().expect("a file").clone();
        assert_eq!(view.scroll_for(&first), None);
        view.remember_scroll_for(&first, 3);
        assert_eq!(view.scroll_for(&first), Some(3));

        // Another file of the same comparison has a place of its own.
        shown(&mut view, "src/b.rs", &modification());
        let second = view.target().expect("a file").clone();
        assert_eq!(view.scroll_for(&second), None);
        assert_eq!(view.scroll_for(&first), Some(3), "a kept its place");

        // The same file between other ends is another comparison.
        view.show(DiffEnd::Index, DiffEnd::Worktree, entry("src/a.rs"));
        view.show(commit(), commit(), entry("src/a.rs"));
        assert_eq!(
            view.scroll_for(&first),
            None,
            "the ends moved, so the places went with them"
        );
        assert_eq!(view.scroll_for(&second), None);
    }

    #[test]
    fn clear_drops_the_patch_the_find_and_the_scroll_memory() {
        let mut view = DiffView::new();
        shown(&mut view, "src/a.rs", &modification());
        let target = view.target().expect("a file").clone();
        view.remember_scroll_for(&target, 2);
        view.set_find("let");
        view.set_wrap_width(Some(40));

        view.clear();
        assert!(view.target().is_none());
        assert!(view.patch().is_none());
        assert!(view.rows().is_empty());
        assert!(!view.pending());
        assert_eq!(view.failure(), None);
        assert_eq!(view.find(), &FindState::default(), "the query goes with it");
        assert_eq!(view.scroll_for(&target), None);
        assert_eq!(view.options(), DiffOptions::default(), "the options stay");
        assert_eq!(view.wrap_width(), Some(40), "and so does the budget");

        // Nothing of the old state is left to be mistaken for the new one.
        assert!(view.show(commit(), commit(), entry("src/a.rs")).is_some());
    }

    #[test]
    fn the_context_cycle_visits_every_setting_and_returns() {
        use pitui_git::desktop::PatchContext::{Lines, WholeFile};
        let mut context = Lines(3);
        let mut seen = Vec::new();
        for _ in 0..6 {
            context = next_context(context);
            seen.push(context);
        }
        assert_eq!(
            seen,
            [Lines(1), Lines(5), Lines(10), WholeFile, Lines(3), Lines(1)]
        );
        // A setting the cycle does not list still moves on to the whole file.
        assert_eq!(next_context(Lines(7)), WholeFile);
    }

    #[test]
    fn the_layout_toggle_goes_both_ways() {
        assert_eq!(DiffLayout::Unified.other(), DiffLayout::SideBySide);
        assert_eq!(DiffLayout::SideBySide.other(), DiffLayout::Unified);
    }

    #[test]
    fn a_scroll_offset_is_kept_for_the_file_it_belongs_to() {
        let mut view = DiffView::new();
        assert!(
            view.show(commit(), DiffEnd::Worktree, entry("src/a.rs"))
                .is_some()
        );
        let a = view.target().unwrap().clone();
        view.remember_scroll_for(&a, 12);
        // The file moved on before the viewer was told; the offset is still a's.
        assert!(
            view.show(commit(), DiffEnd::Worktree, entry("src/b.rs"))
                .is_some()
        );
        view.remember_scroll_for(&a, 20);
        assert_eq!(view.scroll_for(&a), Some(20));
        // Other ends never share a scroll memory.
        let mut foreign = a.clone();
        foreign.target = DiffEnd::Index;
        view.remember_scroll_for(&foreign, 3);
        assert_eq!(view.scroll_for(&foreign), None);
    }

    // Line selection: which line a row shows --------------------------------

    /// `lines` of every row, for the assertions of the line indices.
    fn row_lines(view: &DiffView) -> Vec<[Option<usize>; 2]> {
        view.rows().iter().map(|row| row.lines).collect()
    }

    #[test]
    fn unified_rows_name_their_line_and_headers_name_none() {
        let mut view = DiffView::new();
        shown(&mut view, "x.rs", &two_hunks());
        assert_eq!(
            row_lines(&view),
            [
                [None, None],
                [Some(0), None],
                [Some(1), None],
                [Some(2), None],
                [None, None],
                [Some(0), None],
                [Some(1), None],
            ],
            "the index counts the lines of its own hunk"
        );
    }

    #[test]
    fn split_rows_name_the_line_of_each_side() {
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1,5 +1,5 @@",
            " one",
            "-two",
            "+TWO",
            " three",
            "+four",
        ]);
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        side_by_side(&mut view);
        assert_eq!(
            row_lines(&view),
            [
                [None, None],
                // A context line is the same line on both sides.
                [Some(0), Some(0)],
                // A modification pairs the deletion with the addition.
                [Some(1), Some(2)],
                [Some(3), Some(3)],
                // An addition alone leaves the left side empty.
                [None, Some(4)],
            ]
        );
    }

    #[test]
    fn wrapped_rows_repeat_the_line_they_continue() {
        let mut text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +1 @@",
        ]);
        text.push_str("-aaaaaaaaaaaaaaaaaaaaaaaa\n");
        text.push_str("+b\n");
        let mut view = DiffView::new();
        shown(&mut view, "x.txt", &text);
        view.set_wrap_width(Some(8));

        // Unified: every piece of the deletion names that deletion.
        assert_eq!(
            row_lines(&view),
            [
                [None, None],
                [Some(0), None],
                [Some(0), None],
                [Some(0), None],
                [Some(1), None],
            ]
        );

        // Side by side: the shorter side is padded, and a pad names no line.
        side_by_side(&mut view);
        assert_eq!(
            row_lines(&view),
            [
                [None, None],
                [Some(0), Some(1)],
                [Some(0), None],
                [Some(0), None],
            ]
        );
    }

    #[test]
    fn selectable_names_the_change_lines_only() {
        let mut view = DiffView::new();
        shown(&mut view, "src/main.rs", &modification());
        // A hunk header, a context line and a row past the end name nothing.
        assert_eq!(view.selectable(0), [None, None]);
        assert_eq!(view.selectable(1), [None, None]);
        assert_eq!(view.selectable(9), [None, None]);
        // A unified row keeps its change in the left cell, added or deleted.
        assert_eq!(view.selectable(2), [Some(1), None]);
        assert_eq!(view.selectable(3), [Some(2), None]);

        side_by_side(&mut view);
        assert_eq!(view.selectable(2), [Some(1), Some(2)], "the modified pair");

        // An addition without a deletion leaves the left side empty, so only the
        // right cell is selectable.
        let text = patch(&[
            "diff --git a/x.txt b/x.txt",
            "--- a/x.txt",
            "+++ b/x.txt",
            "@@ -1 +1,2 @@",
            " same",
            "+added",
        ]);
        shown(&mut view, "x.txt", &text);
        assert_eq!(view.selectable(1), [None, None], "the context line");
        assert_eq!(view.selectable(2), [None, Some(1)]);
        assert_eq!(view.selectable(3), [None, None], "past the end");
    }

    #[test]
    fn the_fingerprint_travels_with_the_patch() {
        let mut view = DiffView::new();
        assert_eq!(view.fingerprint(), None, "nothing is shown");
        assert_eq!(view.context(), PatchContext::Lines(3));
        let request = view
            .show(commit(), commit(), entry("src/main.rs"))
            .expect("a request");
        assert_eq!(view.fingerprint(), None, "nothing arrived yet");
        assert!(view.apply(&request, ok(&modification())));
        let first = view.fingerprint().expect("the patch on screen");
        assert_eq!(first, ok(&modification()).expect("text").fingerprint());

        // Another patch of the same file is another fingerprint.
        let request = view.show(commit(), commit(), entry("x.rs")).unwrap();
        assert_eq!(view.fingerprint(), None, "the old one went with the rows");
        assert!(view.apply(&request, ok(&two_hunks())));
        assert_ne!(view.fingerprint(), Some(first));

        // A patch that could not be read has none, so nothing can be selected.
        let retry = view.retry().unwrap();
        assert!(view.apply(&retry, failed()));
        assert_eq!(view.fingerprint(), None);

        // So does a binary patch: its text is sizes only.
        let request = view.show(commit(), commit(), entry("logo.png")).unwrap();
        let binary = PatchText {
            text: patch(&[
                "diff --git a/logo.png b/logo.png",
                "Binary files a/logo.png and b/logo.png differ",
            ]),
            binary: true,
            truncated: false,
            old_size: None,
            new_size: None,
        };
        assert!(view.apply(&request, Ok(binary)));
        assert!(
            view.fingerprint().is_some(),
            "the text is still fingerprinted"
        );
        assert!(view.rows().is_empty(), "but there is no line to select");
        assert!(view.selectable(0) == [None, None]);

        // The context the selection has to name is the one Git was asked with.
        let options = view.options();
        let request = view
            .set_options(DiffOptions {
                context: PatchContext::WholeFile,
                ..options
            })
            .expect("Git is asked again");
        assert_eq!(request.context, PatchContext::WholeFile);
        assert_eq!(view.context(), PatchContext::WholeFile);
        assert_eq!(view.fingerprint(), None, "the rows on screen are gone");
        assert!(view.apply(&request, ok(&modification())));
        assert_eq!(view.context(), PatchContext::WholeFile);
        assert!(view.fingerprint().is_some());

        view.clear();
        assert_eq!(view.fingerprint(), None);
    }
}
