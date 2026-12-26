//! The history of one path as plain data: a file followed through its
//! renames, everything under a directory, or a range of lines of one file —
//! the request in flight with the flag that stops its Git, the list Git
//! answered, the row selected and the two rows picked for a comparison.
//!
//! Nothing here draws, runs Git or reads a clock. [`HistoryState::begin`]
//! hands out the request the view routes through `git_io`, the way the search
//! pane routes its query; the answer is applied only while it is the request
//! still in flight, so the history the user navigated away from, or one begun
//! before a repository switch, never lands. A ⌘/Ctrl-click picks the ends of
//! a comparison the way the history pane does, and the comparison's answer is
//! applied under the same rule.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{
    ChangeKind, Comparison, FileChange,
    history_ops::{
        FileHistory, FileHistoryEntry, HistoryRequest, LineHistory, LineHistoryEntry,
        LineHistoryRequest,
    },
};

use crate::state::{ComparisonRequest, Generation};

/// The most commits one page of a path history lists.
pub const HISTORY_LIMIT: usize = 2000;

/// The most commits one page of a line history lists.
pub const LINE_HISTORY_LIMIT: usize = 500;

/// What the page lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistorySubject {
    /// One file, followed through its renames.
    File {
        path: GitPath,
        from: Option<CommitHash>,
    },
    /// Everything under a directory, changes under it named by their shared
    /// path; nothing outside it, however it shares the prefix.
    Directory {
        path: GitPath,
        from: Option<CommitHash>,
    },
    /// A range of lines of one file, 1-based and inclusive, at the end named.
    Lines {
        path: GitPath,
        from: Option<CommitHash>,
        start: u32,
        end: u32,
    },
}

impl HistorySubject {
    /// The path the page is about.
    pub fn path(&self) -> &GitPath {
        match self {
            HistorySubject::File { path, .. }
            | HistorySubject::Directory { path, .. }
            | HistorySubject::Lines { path, .. } => path,
        }
    }

    /// The commit the walk starts at; `HEAD` when `None`.
    pub fn from(&self) -> Option<&CommitHash> {
        match self {
            HistorySubject::File { from, .. }
            | HistorySubject::Directory { from, .. }
            | HistorySubject::Lines { from, .. } => from.as_ref(),
        }
    }

    /// The page's title.
    pub fn title(&self) -> String {
        let path = self.path().as_str();
        match self {
            HistorySubject::File { .. } => format!("History of {path}"),
            HistorySubject::Directory { .. } => format!("History of {path}/"),
            HistorySubject::Lines { start, end, .. } => {
                format!("History of lines {start}\u{2013}{end} of {path}")
            }
        }
    }
}

/// The Git call a page asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryCall {
    Path(HistoryRequest),
    Lines(LineHistoryRequest),
}

/// One page asked for; the answer is applied only while this is the request
/// in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryPageRequest {
    pub generation: Generation,
    pub sequence: u64,
    pub subject: HistorySubject,
}

/// A request on its way to Git, with the flag that stops it.
#[derive(Clone, Debug)]
pub struct HistoryJob {
    pub request: HistoryPageRequest,
    pub call: HistoryCall,
    pub cancel: Arc<AtomicBool>,
}

/// One commit of the list, whatever the page is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub oid: CommitHash,
    pub short: String,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    /// The author date in strict ISO 8601, as Git's `%aI` prints it.
    pub date: String,
    /// What the commit did, as the row's second line: `M  +3 −1`, the two
    /// names of a rename, `3 files`, or `2 hunks`.
    pub detail: String,
    /// The status letter of the change, when Git named one.
    pub letter: Option<char>,
}

/// The history of one path: the subject, the request in flight, the list or
/// the failure, the row selected and the ends picked for a comparison.
#[derive(Clone, Debug, Default)]
pub struct HistoryState {
    subject: Option<HistorySubject>,
    sequence: u64,
    running: Option<(HistoryPageRequest, Arc<AtomicBool>)>,
    rows: Vec<HistoryRow>,
    has_more: bool,
    /// Whether Git answered the subject on screen, even with an empty list;
    /// a refresh that lands nothing new does not ask again.
    landed: bool,
    failure: Option<String>,
    selected: Option<usize>,
    ends: Option<[usize; 2]>,
    comparison_sequence: u64,
    comparison_request: Option<ComparisonRequest>,
    comparison: Option<Comparison>,
    comparison_failure: Option<String>,
}

impl HistoryState {
    /// The subject of the page on screen; `None` while the page is closed.
    pub fn subject(&self) -> Option<&HistorySubject> {
        self.subject.as_ref()
    }

    pub fn rows(&self) -> &[HistoryRow] {
        &self.rows
    }

    /// Git had more commits than the limit listed.
    pub fn has_more(&self) -> bool {
        self.has_more
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Whether Git answered the subject on screen, even with an empty list.
    pub fn landed(&self) -> bool {
        self.landed
    }

    pub fn running(&self) -> Option<&HistoryPageRequest> {
        self.running.as_ref().map(|(request, _)| request)
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_row(&self) -> Option<&HistoryRow> {
        self.rows.get(self.selected?)
    }

    /// The commit the details pane shows for the page.
    pub fn selected_oid(&self) -> Option<&CommitHash> {
        Some(&self.selected_row()?.oid)
    }

    /// Opens the page on `subject`: the list and the picks of the page before
    /// go, and the Git of a request in flight is stopped. The view follows
    /// with [`Self::begin`].
    pub fn open(&mut self, subject: HistorySubject) {
        self.cancel();
        self.subject = Some(subject);
        self.rows.clear();
        self.has_more = false;
        self.landed = false;
        self.failure = None;
        self.selected = None;
        self.clear_compare();
    }

    /// Forgets the list landed, so the page is read again; the subject and
    /// the picks of a comparison stay.
    pub fn invalidate(&mut self) {
        self.cancel();
        self.rows.clear();
        self.has_more = false;
        self.landed = false;
        self.failure = None;
        self.selected = None;
        self.ends = None;
    }

    /// Closes the page.
    pub fn close(&mut self) {
        self.cancel();
        self.subject = None;
        self.rows.clear();
        self.has_more = false;
        self.landed = false;
        self.failure = None;
        self.selected = None;
        self.clear_compare();
    }

    /// Describes the page to read; `None` while the page is closed or the
    /// same request is already in flight.
    pub fn begin(&mut self, generation: Generation) -> Option<HistoryJob> {
        let subject = self.subject.clone()?;
        let request = HistoryPageRequest {
            generation,
            sequence: self.sequence + 1,
            subject: subject.clone(),
        };
        if self
            .running
            .as_ref()
            .is_some_and(|(running, _)| running.subject == subject)
        {
            return None;
        }
        let call = match &subject {
            HistorySubject::File { path, from } => HistoryCall::Path(HistoryRequest {
                path: path.clone(),
                directory: false,
                from: from.clone(),
                limit: HISTORY_LIMIT,
            }),
            HistorySubject::Directory { path, from } => HistoryCall::Path(HistoryRequest {
                path: path.clone(),
                directory: true,
                from: from.clone(),
                limit: HISTORY_LIMIT,
            }),
            HistorySubject::Lines {
                path,
                from,
                start,
                end,
            } => HistoryCall::Lines(LineHistoryRequest {
                path: path.clone(),
                from: from.clone(),
                start: *start,
                end: *end,
                limit: LINE_HISTORY_LIMIT,
            }),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.sequence += 1;
        let job = HistoryJob {
            request: request.clone(),
            call,
            cancel: cancel.clone(),
        };
        self.running = Some((request, cancel));
        self.failure = None;
        Some(job)
    }

    /// Stops the Git of the request in flight and forgets it; `false` when
    /// none was. The list on screen stays.
    pub fn cancel(&mut self) -> bool {
        let Some((_, cancel)) = self.running.take() else {
            return false;
        };
        cancel.store(true, Ordering::SeqCst);
        true
    }

    /// Applies Git's answer to `request`: the list, or the failure in Git's
    /// words. `false` when the request is no longer the one in flight.
    pub fn apply(
        &mut self,
        request: &HistoryPageRequest,
        answer: Result<HistoryAnswer, String>,
    ) -> bool {
        if self.running.as_ref().map(|(running, _)| running) != Some(request) {
            return false;
        }
        self.running = None;
        self.selected = None;
        self.ends = None;
        self.landed = true;
        match answer {
            Ok(HistoryAnswer::Path(history)) => {
                self.rows = history.entries.into_iter().map(row_of_path).collect();
                self.has_more = history.has_more;
                self.failure = None;
                self.selected = (!self.rows.is_empty()).then_some(0);
            }
            Ok(HistoryAnswer::Lines(history)) => {
                self.rows = history.entries.into_iter().map(row_of_lines).collect();
                self.has_more = history.has_more;
                self.failure = None;
                self.selected = (!self.rows.is_empty()).then_some(0);
            }
            Err(failure) => {
                self.rows.clear();
                self.has_more = false;
                self.failure = Some(failure);
            }
        }
        true
    }

    /// Selects the row at `index`, or nothing with `None`; the picks of a
    /// comparison go with a change of selection.
    pub fn select(&mut self, index: Option<usize>) -> bool {
        let clamped = match index {
            Some(index) if index < self.rows.len() => Some(index),
            _ => None,
        };
        if clamped == self.selected {
            return false;
        }
        self.selected = clamped;
        if self.ends.take().is_some() {
            self.clear_comparison();
        }
        true
    }

    /// Moves the selection by `delta` rows, stopping at the ends; `false`
    /// when nothing moved.
    pub fn move_selection(&mut self, delta: i32) -> bool {
        let len = self.rows.len();
        if len == 0 {
            return false;
        }
        let current = match self.selected {
            Some(index) => index,
            None => return self.select(Some(0)),
        };
        let next = (current as i64 + i64::from(delta)).clamp(0, len as i64 - 1) as usize;
        self.select(Some(next))
    }

    /// The ends of the comparison picked as row indexes, in the order picked.
    pub fn compare_ends(&self) -> Option<(usize, usize)> {
        self.ends.map(|[base, target]| (base, target))
    }

    pub fn is_compare_end(&self, index: usize) -> bool {
        self.ends
            .is_some_and(|[base, target]| base == index || target == index)
    }

    /// ⌘/Ctrl-click on the row at `index`, as the history pane takes it:
    /// without a comparison the selected row becomes the left end and this
    /// row the right; with one, this row replaces the right end unless it
    /// already is an end, which drops the comparison.
    pub fn toggle_end(&mut self, index: usize) -> bool {
        if index >= self.rows.len() {
            return false;
        }
        let Some(selected) = self.selected else {
            return false;
        };
        let next = match self.ends {
            Some([base, target]) if base == index || target == index => None,
            Some([base, _]) => Some([base, index]),
            None if index == selected => None,
            None => Some([selected, index]),
        };
        if next == self.ends {
            return false;
        }
        self.ends = next;
        self.clear_comparison();
        true
    }

    /// Trades the two ends.
    pub fn swap_ends(&mut self) -> bool {
        let Some(ends) = self.ends.as_mut() else {
            return false;
        };
        ends.swap(0, 1);
        self.clear_comparison();
        true
    }

    pub fn clear_compare(&mut self) -> bool {
        let had_ends = self.ends.take().is_some();
        self.clear_comparison();
        had_ends
    }

    /// The ends of the comparison as commit ids, `(base, target)`.
    pub fn end_oids(&self) -> Option<(CommitHash, CommitHash)> {
        let [base, target] = self.ends?;
        Some((
            self.rows.get(base)?.oid.clone(),
            self.rows.get(target)?.oid.clone(),
        ))
    }

    /// The ends picked, oldest first, for the label.
    pub fn picked(&self) -> Option<[&HistoryRow; 2]> {
        let [base, target] = self.ends?;
        Some([self.rows.get(base)?, self.rows.get(target)?])
    }

    /// Describes the comparison to run for the ends picked; `None` without
    /// picks, while its request is in flight or once its files are on screen.
    pub fn begin_comparison(&mut self, generation: Generation) -> Option<ComparisonRequest> {
        if self.comparison_request.is_some() || self.comparison.is_some() {
            return None;
        }
        let (base, target) = self.end_oids()?;
        self.comparison_sequence += 1;
        let request = ComparisonRequest {
            generation,
            base,
            target,
            sequence: self.comparison_sequence,
        };
        self.comparison_request = Some(request.clone());
        self.comparison_failure = None;
        Some(request)
    }

    /// Applies the comparison's answer; `false` for a superseded request or
    /// for ends that changed since.
    pub fn apply_comparison(
        &mut self,
        request: &ComparisonRequest,
        outcome: Result<Comparison, String>,
    ) -> bool {
        if self.comparison_request.as_ref() != Some(request)
            || self.end_oids() != Some((request.base.clone(), request.target.clone()))
        {
            return false;
        }
        self.comparison_request = None;
        match outcome {
            Ok(comparison) => {
                self.comparison = Some(comparison);
            }
            Err(failure) => {
                self.comparison = None;
                self.comparison_failure = Some(failure);
            }
        }
        true
    }

    /// The comparison on screen.
    pub fn comparison(&self) -> Option<&Comparison> {
        self.comparison.as_ref()
    }

    pub fn comparison_failure(&self) -> Option<&str> {
        self.comparison_failure.as_deref()
    }

    pub fn comparison_pending(&self) -> bool {
        self.comparison_request.is_some()
    }

    /// The files of the comparison on screen that touch the page's path — the
    /// file under either of its names, or anything under the directory — in
    /// the comparison's own order.
    pub fn comparison_files(&self) -> Option<Vec<&FileChange>> {
        let comparison = self.comparison.as_ref()?;
        let path = self.subject.as_ref()?.path().as_str();
        let directory = matches!(self.subject, Some(HistorySubject::Directory { .. }));
        Some(
            comparison
                .files
                .iter()
                .filter(|file| touches(file, path, directory))
                .collect(),
        )
    }

    fn clear_comparison(&mut self) {
        self.comparison = None;
        self.comparison_request = None;
        self.comparison_failure = None;
    }
}

/// Whether a changed path is the page's file, under either of its names, or
/// lies under the page's directory.
fn touches(file: &FileChange, path: &str, directory: bool) -> bool {
    let within = |name: &str| {
        if directory {
            name == path
                || name
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.starts_with('/'))
        } else {
            name == path
        }
    };
    within(file.path.as_str())
        || file
            .old_path
            .as_ref()
            .is_some_and(|old| within(old.as_str()))
}

/// Git's answer, by the kind of page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryAnswer {
    Path(FileHistory),
    Lines(LineHistory),
}

/// The row of one commit that changed the path.
fn row_of_path(entry: FileHistoryEntry) -> HistoryRow {
    let letter = entry.kind.letter();
    let mut detail = String::new();
    if let Some(previous) = &entry.previous_path {
        detail.push_str(previous);
        detail.push_str(" \u{2192} ");
        detail.push_str(&entry.path);
    } else if entry.paths_total > 1 {
        detail.push_str(&format!("{} files", entry.paths_total));
    }
    if !detail.is_empty() {
        detail.push_str("   ");
    }
    if entry.paths.is_empty() {
        detail.push_str("merge");
    } else if entry.binary {
        detail.push_str("binary");
    } else {
        detail.push_str(&format!(
            "+{}\u{2009}\u{2212}{}",
            entry.added.unwrap_or(0),
            entry.removed.unwrap_or(0)
        ));
    }
    HistoryRow {
        oid: entry.oid,
        short: entry.short,
        subject: entry.subject,
        author: entry.author,
        author_email: entry.author_email,
        date: entry.date,
        detail,
        letter: (entry.kind != ChangeKind::Unknown).then_some(letter),
    }
}

/// The row of one commit that changed the lines.
fn row_of_lines(entry: LineHistoryEntry) -> HistoryRow {
    let detail = if entry.hunks.is_empty() {
        "binary".to_string()
    } else {
        match entry.hunks.len() {
            1 => format!("1 hunk, {}", hunk_place(&entry.hunks[0])),
            n => format!("{n} hunks"),
        }
    };
    HistoryRow {
        oid: entry.oid,
        short: entry.short,
        subject: entry.subject,
        author: entry.author,
        author_email: entry.author_email,
        date: entry.date,
        detail,
        letter: None,
    }
}

/// Where a hunk sits in the new file: `lines 12–18`, `line 12`, or nothing
/// for a deletion.
fn hunk_place(hunk: &pitui_git::desktop::history_ops::HunkRange) -> String {
    if hunk.new_start == 0 || hunk.new_lines == 0 {
        return String::from("deleted");
    }
    if hunk.new_lines == 1 {
        format!("line {}", hunk.new_start)
    } else {
        format!(
            "lines {}\u{2013}{}",
            hunk.new_start,
            hunk.new_start + hunk.new_lines - 1
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, from: Option<&str>) -> HistorySubject {
        HistorySubject::File {
            path: GitPath::from(path.to_string()),
            from: from.map(|oid| CommitHash(oid.to_string())),
        }
    }

    fn path_entry(oid: &str, subject: &str) -> FileHistoryEntry {
        FileHistoryEntry {
            oid: CommitHash(oid.to_string()),
            short: oid[..8].to_string(),
            subject: subject.to_string(),
            author: "Ada".to_string(),
            author_email: "ada@example.invalid".to_string(),
            date: "2026-12-26T13:18:26+08:00".to_string(),
            kind: ChangeKind::Modified,
            path: "src/a.rs".to_string(),
            previous_path: None,
            added: Some(3),
            removed: Some(1),
            binary: false,
            paths: vec!["src/a.rs".to_string()],
            paths_total: 1,
        }
    }

    fn lines_entry(oid: &str) -> LineHistoryEntry {
        LineHistoryEntry {
            oid: CommitHash(oid.to_string()),
            short: oid[..8].to_string(),
            subject: "touch".to_string(),
            author: "Ada".to_string(),
            author_email: "ada@example.invalid".to_string(),
            date: "2026-12-26T13:18:26+08:00".to_string(),
            path: "src/a.rs".to_string(),
            hunks: vec![pitui_git::desktop::history_ops::HunkRange {
                old_start: 10,
                old_lines: 2,
                new_start: 12,
                new_lines: 2,
            }],
        }
    }

    fn three() -> HistoryState {
        let mut state = HistoryState::default();
        state.open(file("src/a.rs", None));
        let job = state.begin(Generation::first()).unwrap();
        assert!(matches!(job.call, HistoryCall::Path(_)));
        assert!(state.apply(
            &job.request,
            Ok(HistoryAnswer::Path(FileHistory {
                entries: vec![
                    path_entry("1111111111111111", "one"),
                    path_entry("2222222222222222", "two"),
                    path_entry("3333333333333333", "three")
                ],
                has_more: false,
                path: "src/a.rs".to_string(),
            }))
        ));
        state
    }

    #[test]
    fn a_title_names_the_path_the_directory_or_the_lines() {
        assert_eq!(file("src/a.rs", None).title(), "History of src/a.rs");
        let directory = HistorySubject::Directory {
            path: GitPath::from("docs".to_string()),
            from: None,
        };
        assert_eq!(directory.title(), "History of docs/");
        let lines = HistorySubject::Lines {
            path: GitPath::from("src/a.rs".to_string()),
            from: Some(CommitHash("ab".to_string())),
            start: 3,
            end: 9,
        };
        assert_eq!(lines.title(), "History of lines 3\u{2013}9 of src/a.rs");
        assert_eq!(lines.from().map(|oid| oid.0.as_str()), Some("ab"));
    }

    #[test]
    fn a_request_is_built_from_the_subject_and_the_same_one_is_left_alone() {
        let mut state = HistoryState::default();
        assert!(state.begin(Generation::first()).is_none(), "closed");
        state.open(HistorySubject::Lines {
            path: GitPath::from("src/a.rs".to_string()),
            from: Some(CommitHash("ffffffffffffffff".to_string())),
            start: 4,
            end: 7,
        });
        let HistoryJob {
            call,
            request,
            cancel,
        } = state.begin(Generation::first()).unwrap();
        assert!(matches!(
            &call,
            HistoryCall::Lines(LineHistoryRequest {
                start: 4,
                end: 7,
                limit: LINE_HISTORY_LIMIT,
                ..
            })
        ));
        assert_eq!(request.generation, Generation::first());
        assert_eq!(request.sequence, 1);
        assert!(!cancel.load(Ordering::SeqCst));
        assert_eq!(state.running(), Some(&request));
        assert!(state.begin(Generation::first()).is_none());
        assert!(state.cancel());
        assert!(cancel.load(Ordering::SeqCst));
        assert!(!state.apply(
            &request,
            Ok(HistoryAnswer::Lines(LineHistory {
                entries: Vec::new(),
                has_more: false
            }))
        ));
    }

    #[test]
    fn an_answer_becomes_rows_with_the_first_one_selected() {
        let state = three();
        assert_eq!(state.rows().len(), 3);
        assert_eq!(state.selected(), Some(0));
        assert_eq!(
            state.selected_oid().map(|oid| oid.0.as_str()),
            Some("1111111111111111")
        );
        assert_eq!(state.rows()[0].detail, "+3\u{2009}\u{2212}1");
        assert_eq!(state.rows()[0].letter, Some('M'));
        assert!(!state.has_more());
        assert!(state.failure().is_none());
    }

    #[test]
    fn a_failure_clears_the_list_and_says_why() {
        let mut state = HistoryState::default();
        state.open(file("src/a.rs", None));
        let job = state.begin(Generation::first()).unwrap();
        assert!(state.apply(&job.request, Err("fatal: not a git repository".to_string())));
        assert!(state.rows().is_empty());
        assert_eq!(state.failure(), Some("fatal: not a git repository"));
        assert_eq!(state.selected(), None);
    }

    #[test]
    fn a_stale_answer_is_dropped() {
        let mut state = three();
        let landed = HistoryPageRequest {
            generation: Generation::first(),
            sequence: 1,
            subject: file("src/a.rs", None),
        };
        assert!(
            !state.apply(
                &landed,
                Ok(HistoryAnswer::Lines(LineHistory {
                    entries: Vec::new(),
                    has_more: false,
                }))
            ),
            "already landed"
        );
        state.open(file("src/a.rs", None));
        let newer = state.begin(Generation::first()).unwrap();
        assert_ne!(newer.request.sequence, 1);
        assert!(!state.apply(&landed, Err("late".to_string())));
        assert!(state.apply(
            &newer.request,
            Ok(HistoryAnswer::Path(FileHistory {
                entries: vec![path_entry("9999999999999999", "nine")],
                has_more: true,
                path: "src/a.rs".to_string()
            }))
        ));
        assert!(state.has_more());
    }

    #[test]
    fn selection_moves_and_stops_at_the_ends() {
        let mut state = three();
        assert!(state.move_selection(1));
        assert_eq!(state.selected(), Some(1));
        assert!(state.move_selection(5));
        assert_eq!(state.selected(), Some(2));
        assert!(!state.move_selection(1));
        assert!(state.move_selection(-5));
        assert_eq!(state.selected(), Some(0));
        assert!(!state.select(Some(0)));
        assert!(state.select(Some(9)), "out of range selects nothing");
        assert_eq!(state.selected(), None);
        assert!(!state.select(None));
        assert!(state.move_selection(1));
        assert_eq!(state.selected(), Some(0), "from nothing, the first row");
    }

    #[test]
    fn ends_are_picked_traded_and_dropped_like_the_history_pane() {
        let mut state = three();
        state.select(None);
        assert!(!state.toggle_end(1), "nothing selected as the left end");
        state.select(Some(0));
        assert!(state.toggle_end(2));
        assert_eq!(state.compare_ends(), Some((0, 2)));
        assert!(state.is_compare_end(2));
        assert!(state.toggle_end(1));
        assert_eq!(
            state.compare_ends(),
            Some((0, 1)),
            "the right end is replaced"
        );
        assert!(state.toggle_end(1));
        assert_eq!(
            state.compare_ends(),
            None,
            "an end dropped again drops the comparison"
        );
        state.toggle_end(2);
        assert!(state.swap_ends());
        assert_eq!(state.compare_ends(), Some((2, 0)));
        assert!(state.select(Some(1)));
        assert_eq!(
            state.compare_ends(),
            None,
            "a new selection drops the picks"
        );
        state.toggle_end(2);
        assert!(state.clear_compare());
        assert!(!state.clear_compare());
    }

    #[test]
    fn a_comparison_runs_for_the_ends_and_lands_only_for_them() {
        let mut state = three();
        assert!(state.begin_comparison(Generation::first()).is_none());
        state.select(Some(0));
        state.toggle_end(2);
        let request = state.begin_comparison(Generation::first()).unwrap();
        assert_eq!(request.base.0, "1111111111111111");
        assert_eq!(request.target.0, "3333333333333333");
        assert!(state.comparison_pending());
        assert!(state.begin_comparison(Generation::first()).is_none());
        assert!(state.apply_comparison(&request, Err("fatal: bad revision".to_string())));
        assert_eq!(state.comparison_failure(), Some("fatal: bad revision"));
        let request = state.begin_comparison(Generation::first()).unwrap();
        assert!(state.toggle_end(1), "the right end moves while it runs");
        assert!(!state.apply_comparison(&request, Err("late".to_string())));
        assert!(!state.comparison_pending());
        assert!(state.comparison_failure().is_none());
        state.toggle_end(1);
        assert_eq!(state.compare_ends(), None);
        state.toggle_end(1);
        let request = state.begin_comparison(Generation::first()).unwrap();
        assert!(state.apply_comparison(
            &request,
            Ok(Comparison {
                base: pitui_git::desktop::DiffEnd::Commit(request.base.clone()),
                target: pitui_git::desktop::DiffEnd::Commit(request.target.clone()),
                files: Vec::new(),
            })
        ));
        assert!(state.comparison().is_some());
        assert!(
            state.begin_comparison(Generation::first()).is_none(),
            "on screen already"
        );
    }

    #[test]
    fn rows_describe_renames_merges_directories_and_hunks() {
        let mut entry = path_entry("1111111111111111", "move");
        entry.kind = ChangeKind::Renamed;
        entry.previous_path = Some("old.rs".to_string());
        entry.path = "new.rs".to_string();
        let row = row_of_path(entry);
        assert_eq!(row.detail, "old.rs \u{2192} new.rs   +3\u{2009}\u{2212}1");
        assert_eq!(row.letter, Some('R'));

        let mut merge = path_entry("2222222222222222", "merge");
        merge.paths.clear();
        merge.added = None;
        merge.removed = None;
        assert_eq!(row_of_path(merge).detail, "merge");

        let mut directory = path_entry("3333333333333333", "many");
        directory.paths_total = 7;
        assert_eq!(
            row_of_path(directory).detail,
            "7 files   +3\u{2009}\u{2212}1"
        );

        let mut binary = path_entry("4444444444444444", "bits");
        binary.binary = true;
        binary.added = None;
        binary.removed = None;
        assert_eq!(row_of_path(binary).detail, "binary");

        assert_eq!(
            row_of_lines(lines_entry("5555555555555555")).detail,
            "1 hunk, lines 12\u{2013}13"
        );
        let mut two = lines_entry("6666666666666666");
        two.hunks.push(pitui_git::desktop::history_ops::HunkRange {
            old_start: 0,
            old_lines: 0,
            new_start: 30,
            new_lines: 1,
        });
        assert_eq!(row_of_lines(two).detail, "2 hunks");
        let mut none = lines_entry("7777777777777777");
        none.hunks.clear();
        assert_eq!(row_of_lines(none).detail, "binary");
    }

    #[test]
    fn opening_another_page_stops_the_one_in_flight_and_clears_the_list() {
        let mut state = three();
        let job = state.begin(Generation::first()).unwrap();
        state.open(file("docs", None));
        assert!(job.cancel.load(Ordering::SeqCst));
        assert!(state.rows().is_empty());
        assert_eq!(state.selected(), None);
        assert_eq!(
            state.subject().map(HistorySubject::title).as_deref(),
            Some("History of docs")
        );
        state.close();
        assert!(state.subject().is_none());
        assert!(state.begin(Generation::first()).is_none());
    }

    #[test]
    fn invalidating_forgets_the_list_and_the_page_is_read_again() {
        let mut state = three();
        assert!(state.landed());
        assert!(state.toggle_end(1));
        state.invalidate();
        assert!(state.rows().is_empty());
        assert!(!state.has_more());
        assert_eq!(state.selected(), None);
        assert!(!state.landed(), "nothing is on screen until Git answers");
        assert!(state.subject().is_some(), "the subject stays");
        assert_eq!(state.compare_ends(), None, "the picks go with the list");
        assert!(
            state.begin(Generation::first()).is_some(),
            "the page is read again"
        );
    }

    #[test]
    fn an_empty_list_is_an_answer_that_landed() {
        let mut state = HistoryState::default();
        assert!(!state.landed());
        state.open(file("src/a.rs", None));
        let job = state.begin(Generation::first()).unwrap();
        assert!(!state.landed(), "nothing before the answer");
        assert!(state.apply(
            &job.request,
            Ok(HistoryAnswer::Path(FileHistory {
                entries: vec![],
                has_more: false,
                path: "src/a.rs".to_string(),
            }))
        ));
        assert!(state.landed());
        assert!(
            state.begin(Generation::first()).is_some(),
            "nothing is in flight once the answer landed"
        );
        state.close();
        assert!(!state.landed());
    }
}
