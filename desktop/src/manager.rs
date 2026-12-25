//! The repository manager as plain data: the book on screen, the list it
//! flattens into, the selection, the filter, every dialog the manager opens and
//! the summary state a Git answer lands in.
//!
//! Nothing here draws, starts a thread or runs Git. The view reads
//! [`Manager::rows`], hands keystrokes and clicks to the methods that take them,
//! runs what [`Manager::summary_request`], [`Manager::init_request`] and
//! [`Manager::start_scan`] hand out, and brings the answers back to
//! [`Manager::apply_summary`], [`Manager::finish_init`] and
//! [`Manager::apply_scan`].
//!
//! Five rules carry the module. Removing a repository forgets the entry and
//! leaves the directory where it is — the rule the book has, and the reason
//! nothing here deletes anything at all. A row is selected by index but
//! remembered by path, so a rebuild that moves the rows keeps the selection on
//! the same repository, and a repository that vanished hands it to the first
//! row. Every answer that arrives from a background thread carries a generation,
//! and an answer whose generation or path is not the one being waited for is
//! dropped, so a slow repository cannot overwrite a faster one. A book that may
//! not be written is never written, and then no failure is reported either: the
//! notice that came from loading it already says why. And a dialog is one
//! [`Pending`] value, not a set of flags — at most one is open, and cancelling it
//! changes nothing anywhere else.
//!
//! Times are unix seconds the caller supplies ([`now`] reads the clock, so the
//! view calls it and a test passes fixed numbers). Where the book came from and
//! whether it may be saved stay with the book itself ([`Book::path`],
//! [`Book::writable`]), which is the one place they cannot drift from.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use pitui_git::GitFailure;
use pitui_git::desktop::{
    init::{self, InitError, InitOptions, InitReport},
    remote_ops,
    scan::{ScanError, ScanHit, ScanOutcome},
    summary::RepoSummary,
};

use crate::activity::ActivityId;
use crate::config::{Book, Entry, Group, LoadOutcome, LoadStatus};
use crate::remote_dialogs::{CloneDraft, ClonePhase, TestSummary};
use crate::state::display_path;

/// How many repositories the Recent section lists. The section is a shortcut,
/// not a second copy of the book: anything older than this is still under its
/// group or at the top level.
pub const RECENT_LIMIT: usize = 5;

/// The `.gitignore` a new repository can start with: a label for the dialog and
/// the exact bytes of the file. The first entry creates no file at all, and every
/// other one is what that platform or toolchain writes into a fresh project.
pub const INIT_TEMPLATES: &[(&str, &str)] = &[
    ("None", ""),
    ("macOS", ".DS_Store\n"),
    ("Windows", "Thumbs.db\nDesktop.ini\n"),
    ("Rust", "/target\n"),
    ("Node", "node_modules/\n"),
    ("Python", "__pycache__/\n*.pyc\n.venv/\n"),
    ("Go", "/bin/\n/dist/\n"),
];

/// Now, in unix seconds: what the view passes where a test passes a number.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |passed| passed.as_secs())
}

/// A line of the list the sidebar shows. Flattened, so the view draws an index
/// without walking the group tree itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Row {
    /// A repository in the Recent section: opened before, the most recent one
    /// first, at most [`RECENT_LIMIT`] of them. The same repository normally has
    /// an [`Row::Entry`] too, and that is intended — the section is a shortcut
    /// to a repository that also lives somewhere in the list.
    Recent { path: PathBuf },
    /// A group header. `count` counts the entries directly in the group and in
    /// every group below it, so a group holding nothing but a subgroup of five
    /// repositories says five while it lists none of its own. `expanded` is how
    /// the row is drawn and whether its rows follow it.
    Group {
        path: Vec<String>,
        name: String,
        expanded: bool,
        count: usize,
    },
    /// One repository under its group, or at the top level when it is in none.
    /// `name` is the alias, or the last component of the path when there is no
    /// alias; `sub` is the parent directory, or the group path when the entry has
    /// one. `missing` is set when the path is not on disk right now — a
    /// repository may be on a volume that is not mounted, so it is listed and
    /// never dropped, and no Git is run for it.
    Entry {
        path: PathBuf,
        name: String,
        sub: String,
        missing: bool,
    },
}

impl Row {
    /// The repository the row names; `None` for a group header.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Recent { path } | Self::Entry { path, .. } => Some(path),
            Self::Group { .. } => None,
        }
    }
}

/// What loading the book found worth saying, shown once and then dismissed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Notice {
    /// The file was not a book. Its bytes went to `kept` when they could, so
    /// nothing the user may still want is gone.
    Corrupt { kept: Option<PathBuf> },
    /// The file was written by a newer app, so this app will not write over it.
    TooNew { found: u32, supported: u32 },
    /// There is no data directory: the book lives in memory for this run only.
    ReadOnly,
    /// The file parsed, but `skipped` entries were invalid and dropped.
    Repaired { skipped: usize },
}

/// Where the summary of the selected repository stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SummaryStatus {
    /// The path is not on disk, so no Git was run for it and none will be.
    Missing,
    /// Waiting for the answer to [`Manager::summary_request`].
    Loading,
    /// Git answered.
    Loaded(Arc<RepoSummary>),
    /// Git refused, in its own words. The message is the failure's `Display`
    /// kept as it came: shortening it for a banner is the view's call.
    Failed(String),
}

/// The summary of one repository: which repository, which request, and what came
/// back so far.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SummaryState {
    /// The repository the summary is about, exactly as the book holds it.
    pub path: PathBuf,
    /// Counts every request ever made, so the answer to an earlier selection is
    /// recognised and dropped.
    pub generation: u64,
    pub status: SummaryStatus,
}

/// What the view should open: the repository, and whether its summary still has
/// to be fetched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenRequest {
    pub path: PathBuf,
    /// The selection moved to this repository and its summary is
    /// [`SummaryStatus::Loading`], so [`Manager::summary_request`] has a request
    /// for it now.
    pub summary_needed: bool,
}

/// The dialog that is open; at most one at a time. Each carries its own draft, so
/// cancelling it is dropping the value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Pending {
    /// "Remove this repository from the list?" The directory stays where it is,
    /// which is why removing asks and deleting never happens.
    Remove { path: PathBuf, name: String },
    /// A repository to create. Boxed: it is the largest draft and every other
    /// variant is cheap to move.
    Init(Box<InitDraft>),
    /// A repository to clone: the URL, the folder and the job. Boxed like
    /// [`Init`](Self::Init); see [`CloneDraft`] for what it holds. The job
    /// itself belongs to the app ([`crate::activity`]), and its answer comes
    /// back through [`Manager::clone_landed`] and [`Manager::clone_ended`].
    Clone(Box<CloneDraft>),
    /// A group to create under `parent`, which is `None` for a top-level one.
    NewGroup {
        parent: Option<Vec<String>>,
        name: String,
    },
    /// Repositories to add: what a scan found, or folders the user picked.
    Import(ImportDraft),
}

/// What the init dialog has so far. The validation lives in
/// [`Manager::init_request`], which runs no Git, and what Git then said lands in
/// [`InitDraft::error`] without closing the dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InitDraft {
    /// The directory to create the repository in; `None` until the user chose
    /// one, and then there is no target yet.
    pub parent: Option<PathBuf>,
    /// The directory to create, typed by the user.
    pub name: String,
    /// The initial branch; empty leaves the choice to Git.
    pub branch: String,
    /// Which of [`INIT_TEMPLATES`] is selected, as an index into it.
    pub template: usize,
    /// Why Git refused, in its own words, for the dialog to show in place.
    pub error: Option<String>,
}

/// What an import item is worth: to be added, already there, or no repository at
/// all.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImportVerdict {
    /// Not in the book yet; checking it adds it.
    New,
    /// The book already holds this path, so importing it would change nothing.
    Duplicate,
    /// Discovery refused it: not a repository, or unreadable. `reason` is what
    /// discovery said.
    Invalid { reason: String },
}

/// One repository the import dialog offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportItem {
    pub path: PathBuf,
    pub verdict: ImportVerdict,
    /// Whether [`Manager::import_checked`] will add it. Only an
    /// [`ImportVerdict::New`] item can be checked; a duplicate or an invalid one
    /// is listed to be seen and never to be chosen.
    pub checked: bool,
}

/// What the import dialog shows: the items, whether the walk is still running or
/// was cut short, and the generation its answer has to carry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportDraft {
    /// The dialog's title: `Scan <root>`, or `Add repositories`.
    pub title: String,
    pub items: Vec<ImportItem>,
    /// The walk stopped at its limit, so repositories it never reached are
    /// missing from `items`.
    pub truncated: bool,
    /// The scan is still running, and `items` is what arrived so far — nothing.
    pub scanning: bool,
    /// Why the scan did not run at all.
    pub error: Option<String>,
    /// Identifies this scan; an outcome with another one is dropped.
    pub generation: u64,
}

/// What a selected row names, so a rebuild can find it again in the rows it
/// makes: a repository, which may be listed twice, or a group, which is one row
/// however many rows sit under it.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Anchor {
    Repository(PathBuf),
    Group(Vec<String>),
}

const NO_INIT_DIALOG: &str = "No repository is being created";
const NO_INIT_PARENT: &str = "Choose a directory to create the repository in";

/// The repository manager: the book and everything on screen around it.
#[derive(Clone, Debug)]
pub struct Manager {
    book: Book,
    notice: Option<Notice>,
    /// Flattened from the book by the private `rebuild`, which every mutation
    /// that can change the list runs.
    rows: Vec<Row>,
    selected: Option<usize>,
    filter: String,
    /// The groups that are closed, by path. Everything is open unless it is
    /// listed here, so a group that appears later starts open.
    collapsed: Vec<Vec<String>>,
    summary: Option<SummaryState>,
    /// Counts every summary request ever made; see [`SummaryState::generation`].
    summary_generation: u64,
    /// Counts every scan ever started; see [`ImportDraft::generation`].
    scan_generation: u64,
    pending: Option<Pending>,
    /// Set by the view while Git is creating the repository, so the dialog can
    /// disable its button; see [`Manager::set_init_in_flight`].
    init_in_flight: bool,
    /// The activity of the clone the dialog is waiting for; `None` when none
    /// runs. The app clears it when the clone ends, whichever window is open.
    clone_activity: Option<ActivityId>,
    save_failure: Option<String>,
}

impl Manager {
    /// A manager over a book that was just loaded. The list is flattened at once,
    /// its first row is selected and that repository's summary is asked for, and
    /// [`Manager::notice`] says what loading found — which is nothing for a book
    /// that loaded clean.
    pub fn new(outcome: LoadOutcome) -> Self {
        let notice = match &outcome.status {
            LoadStatus::Corrupt { kept, .. } => Some(Notice::Corrupt { kept: kept.clone() }),
            LoadStatus::TooNew { found, supported } => Some(Notice::TooNew {
                found: *found,
                supported: *supported,
            }),
            LoadStatus::NoDataDir => Some(Notice::ReadOnly),
            // A repaired book is worth a word only when something was dropped.
            LoadStatus::Repaired { skipped } if *skipped > 0 => {
                Some(Notice::Repaired { skipped: *skipped })
            }
            LoadStatus::Loaded | LoadStatus::Missing | LoadStatus::Repaired { .. } => None,
        };
        let mut manager = Self {
            book: outcome.book,
            notice,
            rows: Vec::new(),
            selected: None,
            filter: String::new(),
            collapsed: Vec::new(),
            summary: None,
            summary_generation: 0,
            scan_generation: 0,
            pending: None,
            init_in_flight: false,
            clone_activity: None,
            save_failure: None,
        };
        manager.rebuild();
        manager
    }

    /// The book, for everything the manager does not wrap: an entry's
    /// `added_at`, the group tree, the source roots.
    pub fn book(&self) -> &Book {
        &self.book
    }

    /// Whether a change can be saved at all. A read-only book still changes in
    /// memory — the user can look, and even group things, for this run — but
    /// nothing is written and no failure is reported. The list marks such a
    /// book "read-only" for as long as the window is open, since the notice
    /// that explains it can be dismissed.
    pub fn writable(&self) -> bool {
        self.book.writable()
    }

    /// How many repositories the book holds, each counted once: the Recent
    /// section shows some of them twice and this does not.
    pub fn entries_count(&self) -> usize {
        self.book.len()
    }

    /// What loading the book found; `None` once dismissed, and when there was
    /// nothing to say.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// Dismisses the notice. It does not come back until the book is loaded
    /// again.
    pub fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    /// The list as it is on screen, rebuilt after every mutation that can change
    /// it. A selection is an index into this.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The selected row, as an index into [`Manager::rows`]; `None` when the list
    /// is empty or the filter matched nothing.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Selects `index`, clamped to the last row; no selection at all when there
    /// are no rows. Selecting a group header selects no repository, and the
    /// summary is dropped until a repository is selected again.
    pub fn select(&mut self, index: usize) {
        let Some(last) = self.rows.len().checked_sub(1) else {
            self.set_selected(None);
            return;
        };
        self.set_selected(Some(index.min(last)));
    }

    /// Moves the selection by `delta` rows, stopping at either end, and says
    /// whether it moved. From no selection at all a move lands on the first row.
    pub fn move_selection(&mut self, delta: isize) -> bool {
        let Some(last) = self.rows.len().checked_sub(1) else {
            self.set_selected(None);
            return false;
        };
        let from = self.selected.unwrap_or(0);
        let target = (from as isize + delta).clamp(0, last as isize) as usize;
        let moved = self.selected != Some(target);
        self.set_selected(Some(target));
        moved
    }

    /// The repository of the selected row; `None` for a group header and for an
    /// empty list.
    pub fn selected_path(&self) -> Option<&Path> {
        self.selected.and_then(|index| self.rows[index].path())
    }

    /// The book's entry for the selected repository.
    pub fn selected_entry(&self) -> Option<&Entry> {
        self.book.get(self.selected_path()?)
    }

    /// The filter as it was typed, spaces included.
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Sets the filter and rebuilds the list. A blank filter is no filter: the
    /// groups come back, and the Recent section with them.
    pub fn set_filter(&mut self, query: &str) {
        self.filter = query.to_owned();
        self.rebuild();
    }

    /// Opens or closes the group at `path`. Closing a group whose repository was
    /// selected selects the group header instead: the repository is not on screen
    /// any more, and the header is where the user just clicked.
    pub fn toggle_group(&mut self, path: &[String]) {
        let Some(path) = normalized(path) else {
            return;
        };
        let closing = !self.collapsed.contains(&path);
        if closing {
            self.collapsed.push(path.clone());
        } else {
            self.collapsed.retain(|other| other != &path);
        }
        // Asked before the rebuild takes those rows away.
        let selected_inside = closing
            && self
                .selected_path()
                .and_then(|path| self.book.get(path))
                .is_some_and(|entry| entry.group().starts_with(&path[..]));
        self.rebuild();
        if selected_inside {
            self.select_group(&path);
        }
    }

    /// Closes every group, leaving the headers as the list.
    pub fn collapse_all(&mut self) {
        let mut paths = Vec::new();
        collect_paths(self.book.groups(), &[], &mut paths);
        self.collapsed = paths;
        self.rebuild();
    }

    /// Opens every group, which is also how the list starts.
    pub fn expand_all(&mut self) {
        self.collapsed.clear();
        self.rebuild();
    }

    /// The summary of the selected repository, with what arrived so far.
    pub fn summary(&self) -> Option<&SummaryState> {
        self.summary.as_ref()
    }

    /// The repository and the generation to fetch a summary for, while the
    /// current one is loading; `None` when nothing is wanted. The view runs
    /// `pitui_git::desktop::summary::summary` on a background thread and brings
    /// the answer to [`Manager::apply_summary`].
    pub fn summary_request(&self) -> Option<(PathBuf, u64)> {
        let state = self.summary.as_ref()?;
        matches!(state.status, SummaryStatus::Loading)
            .then(|| (state.path.clone(), state.generation))
    }

    /// Lands a summary, and says whether it was this one that was being waited
    /// for. An answer whose generation or path is not the current loading one is
    /// dropped, so a slow repository cannot overwrite a faster one and a
    /// repository the user just left cannot come back as the selection's summary.
    pub fn apply_summary(
        &mut self,
        path: PathBuf,
        generation: u64,
        result: Result<RepoSummary, GitFailure>,
    ) -> bool {
        if !self.summary.as_ref().is_some_and(|state| {
            matches!(state.status, SummaryStatus::Loading)
                && state.generation == generation
                && state.path == path
        }) {
            return false;
        }
        let status = match result {
            Ok(summary) => SummaryStatus::Loaded(Arc::new(summary)),
            Err(failure) => SummaryStatus::Failed(failure.to_string()),
        };
        self.summary = Some(SummaryState {
            path,
            generation,
            status,
        });
        true
    }

    /// Asks for the summary of the selected repository again, with a new
    /// generation, so an answer that was still loading is dropped when it
    /// arrives. A path that is not on disk asks for nothing: it is
    /// [`SummaryStatus::Missing`] again.
    pub fn refresh_summary(&mut self) {
        let path = self.selected_path().map(|path| path.to_path_buf());
        self.start_summary(path);
    }

    /// Opens the selected repository: the book is bumped and saved, the Recent
    /// section moves it to the front, and the summary is asked for when the
    /// selection came here from another repository. `None` when a group header is
    /// selected, or nothing is.
    pub fn open_selected(&mut self, now: u64) -> Option<OpenRequest> {
        let path = self.selected_path()?.to_path_buf();
        Some(self.open_path(path, now))
    }

    /// Records that a main window opened `path` at `now`: the book is bumped
    /// and saved and the list rebuilt, with the selection where it was. The
    /// manager's own opens go through [`Self::open_path`], which selects the
    /// repository too and counts the open itself.
    pub fn record_open(&mut self, path: PathBuf, now: u64) {
        self.book.open(path, now);
        self.save();
        self.rebuild();
    }

    /// Opens `path`, which is also what a dropped folder and a double click do: a
    /// repository the book has never seen is added, one it has is bumped and
    /// moved to the front of the Recent section, and the selection follows.
    pub fn open_path(&mut self, path: PathBuf, now: u64) -> OpenRequest {
        self.book.open(path.clone(), now);
        self.save();
        self.rebuild();
        self.select_path(&path);
        OpenRequest {
            summary_needed: self.summary.as_ref().is_some_and(|state| {
                state.path == path && matches!(state.status, SummaryStatus::Loading)
            }),
            path,
        }
    }

    /// Folders dropped on the window: the first of them is opened, exactly as if
    /// it was double clicked, and the rest are ignored. `None` when nothing was
    /// dropped. Whether the folder is a repository at all is not this module's
    /// question — the app answers that with its usual banner when it is not.
    pub fn dropped(&mut self, paths: Vec<PathBuf>, now: u64) -> Option<OpenRequest> {
        let path = paths.into_iter().next()?;
        Some(self.open_path(path, now))
    }

    /// Asks whether the repository at `path` may leave the list. `name` is what
    /// the dialog calls it: the alias, or the last component of the path.
    pub fn ask_remove(&mut self, path: &Path) {
        self.pending = Some(Pending::Remove {
            path: path.to_path_buf(),
            name: self.name_of(path),
        });
    }

    /// Starts a new repository: the dialog, with `parent` as the directory to
    /// create it in and everything else empty. [`InitDraft::template`] starts at
    /// the first [`INIT_TEMPLATES`] entry, which creates no `.gitignore`.
    pub fn start_init(&mut self, parent: Option<PathBuf>) {
        self.pending = Some(Pending::Init(Box::new(InitDraft {
            parent,
            name: String::new(),
            branch: String::new(),
            template: 0,
            error: None,
        })));
    }

    /// Starts a group under `parent`, which is `None` for a top-level one.
    pub fn ask_new_group(&mut self, parent: Option<Vec<String>>) {
        self.pending = Some(Pending::NewGroup {
            parent,
            name: String::new(),
        });
    }

    /// Starts a scan of `root` and returns the generation its outcome has to
    /// carry. The view runs `pitui_git::desktop::scan::scan` on a background
    /// thread and brings the result to [`Manager::apply_scan`].
    pub fn start_scan(&mut self, root: PathBuf) -> u64 {
        self.scan_generation += 1;
        let generation = self.scan_generation;
        self.pending = Some(Pending::Import(ImportDraft {
            title: format!("Scan {}", display_path(&root)),
            items: Vec::new(),
            truncated: false,
            scanning: true,
            error: None,
            generation,
        }));
        generation
    }

    /// Shows folders the user picked — or whatever else ran discovery — as an
    /// import list. A path discovery refused is [`ImportVerdict::Invalid`] and
    /// never checked; a path the book already holds is a duplicate and never
    /// checked either.
    pub fn start_add(&mut self, results: Vec<(PathBuf, Result<(), String>)>) {
        let mut items = Vec::with_capacity(results.len());
        for (path, verdict) in results {
            let verdict = match verdict {
                Ok(()) if self.book.get(&path).is_some() => ImportVerdict::Duplicate,
                Ok(()) => ImportVerdict::New,
                Err(reason) => ImportVerdict::Invalid { reason },
            };
            items.push(ImportItem {
                checked: matches!(verdict, ImportVerdict::New),
                verdict,
                path,
            });
        }
        self.pending = Some(Pending::Import(ImportDraft {
            title: "Add repositories".to_owned(),
            items,
            truncated: false,
            scanning: false,
            error: None,
            generation: self.scan_generation,
        }));
    }

    /// Lands a scan, and says whether it was this scan that was being waited for.
    /// The outcome of a scan that was cancelled, or that a newer scan replaced, is
    /// dropped. The hits come in the walk's order, by path; a repository the book
    /// already holds is listed as a duplicate, so the user sees it and cannot add
    /// it twice.
    pub fn apply_scan(&mut self, generation: u64, result: Result<ScanOutcome, ScanError>) -> bool {
        let Some(pending) = self.pending.take() else {
            return false;
        };
        match pending {
            Pending::Import(draft) if draft.generation == generation && draft.scanning => {
                self.pending = Some(Pending::Import(scan_outcome(draft, result, &self.book)));
                true
            }
            // Another dialog, or a scan that is over: it stays as it was.
            other => {
                self.pending = Some(other);
                false
            }
        }
    }

    /// Checks or unchecks item `index`. A duplicate or an invalid item cannot be
    /// checked: it is listed to be seen, not to be chosen.
    pub fn toggle_item(&mut self, index: usize) {
        let Some(Pending::Import(draft)) = &mut self.pending else {
            return;
        };
        let Some(item) = draft.items.get_mut(index) else {
            return;
        };
        if matches!(item.verdict, ImportVerdict::New) {
            item.checked = !item.checked;
        }
    }

    /// Checks every item that can be added.
    pub fn check_all(&mut self) {
        self.check_items(true);
    }

    /// Unchecks every item, so importing now adds nothing.
    pub fn uncheck_all(&mut self) {
        self.check_items(false);
    }

    /// Adds every checked item, closes the dialog and returns how many were
    /// added. The repositories are recorded without being opened, so the Recent
    /// section keeps its order; a duplicate that is checked anyway adds nothing,
    /// and the book is only saved when something changed.
    pub fn import_checked(&mut self, now: u64) -> usize {
        let Some(pending) = self.pending.take() else {
            return 0;
        };
        let Pending::Import(draft) = pending else {
            self.pending = Some(pending);
            return 0;
        };
        if draft.scanning {
            // Nothing has arrived yet, so there is nothing to add: the dialog
            // stays until the scan lands or is cancelled.
            self.pending = Some(Pending::Import(draft));
            return 0;
        }
        let mut added = 0;
        for item in &draft.items {
            if item.checked
                && matches!(item.verdict, ImportVerdict::New)
                && self.book.add(item.path.clone(), now)
            {
                added += 1;
            }
        }
        if added > 0 {
            self.save();
            self.rebuild();
        }
        added
    }

    /// The dialog that is open, for the view to draw.
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// Performs the pending dialog: for a removal that is the removal, for a
    /// group it is creating the group, and a blank group name creates nothing. An
    /// init or an import dialog is not confirmed this way — it has
    /// [`Manager::init_request`] and [`Manager::import_checked`] — so this
    /// returns `false` and leaves it open. `false`, too, when nothing is pending.
    pub fn confirm_pending(&mut self) -> bool {
        let Some(pending) = self.pending.take() else {
            return false;
        };
        match pending {
            Pending::Remove { path, .. } => self.remove_entry(&path),
            Pending::NewGroup { parent, name } => self.create_group(parent.as_deref(), &name),
            other => {
                self.pending = Some(other);
                false
            }
        }
    }

    /// Closes the dialog and forgets the draft. Nothing was done: no repository
    /// removed, none created, no group made, nothing imported.
    pub fn cancel_pending(&mut self) {
        self.pending = None;
        self.init_in_flight = false;
        // A clone in flight is not cancelled by closing a dialog — see
        // [`Manager::request_clone_cancel`] — so its activity is kept until
        // the app reports how it ended.
    }

    /// Sets the name of the group being created.
    pub fn set_group_name(&mut self, name: &str) {
        if let Some(Pending::NewGroup { name: draft, .. }) = &mut self.pending {
            *draft = name.to_owned();
        }
    }

    /// Renames the group at `path`; its entries and subgroups follow. `false`
    /// when there is no such group, when the new name is blank, or when a sibling
    /// already has it.
    pub fn rename_group(&mut self, path: &[String], new_name: &str) -> bool {
        if !self.book.rename_group(path, new_name) {
            return false;
        }
        // A closed subgroup is still the same subgroup under its new name.
        for collapsed in &mut self.collapsed {
            if collapsed.len() >= path.len() && collapsed[..path.len()] == *path {
                collapsed[path.len() - 1] = new_name.trim().to_owned();
            }
        }
        self.save();
        self.rebuild();
        true
    }

    /// Removes the group at `path` without asking, because nothing is lost: the
    /// entries that were in it move to its parent — to no group at all, for a
    /// top-level one — and its subgroups are lifted one level up. `false` when
    /// there is no such group.
    pub fn delete_group(&mut self, path: &[String]) -> bool {
        if !self.book.group_exists(path) {
            return false;
        }
        self.book.delete_group(path);
        self.save();
        self.rebuild();
        true
    }

    /// Moves the selected repository into `group` (`None` is no group at all).
    /// `false` when nothing is selected, or when the book refuses the move.
    pub fn move_selected_to_group(&mut self, group: Option<Vec<String>>) -> bool {
        let Some(path) = self.selected_path().map(|path| path.to_path_buf()) else {
            return false;
        };
        if !self.book.move_to_group(&path, group) {
            return false;
        }
        self.save();
        self.rebuild();
        true
    }

    /// Gives a repository an alias, trimmed; `None` and a blank alias both remove
    /// it. `false` when the book does not hold the repository.
    pub fn set_alias(&mut self, path: &Path, alias: Option<String>) -> bool {
        if !self.book.set_alias(path, alias) {
            return false;
        }
        self.save();
        self.rebuild();
        true
    }

    /// Points the repository listed at `old` — one that moved on disk — at
    /// `new`, once the user found it again. The entry keeps its alias, group and
    /// counters; the book is saved, the relocated repository stays selected and
    /// its summary is asked for afresh. `false` — and nothing changed — when the
    /// book does not hold `old`, or already holds `new`.
    pub fn relocate(&mut self, old: &Path, new: PathBuf) -> bool {
        if !self.book.relocate(old, new.clone()) {
            return false;
        }
        self.save();
        let was_selected = self.selected_path() == Some(old);
        self.rebuild();
        if was_selected {
            // Selecting the new path asks for its summary; a filter that hides
            // it leaves the selection — and the summary — where the rebuild put
            // them.
            self.select_path(&new);
        }
        true
    }

    /// Registers a directory to scan; `false` when it was already registered.
    pub fn add_source_root(&mut self, path: PathBuf) -> bool {
        if !self.book.add_source_root(path) {
            return false;
        }
        self.save();
        true
    }

    /// Forgets a source root. The directory itself is not touched.
    pub fn remove_source_root(&mut self, path: &Path) -> bool {
        if !self.book.remove_source_root(path) {
            return false;
        }
        self.save();
        true
    }

    /// The directory the init dialog would create, or `None` when it has no
    /// parent yet or the name is not one a directory can have.
    pub fn init_target(&self) -> Option<PathBuf> {
        let draft = self.init_draft()?;
        let name = draft.name.trim();
        if validate_name(name).is_some() {
            return None;
        }
        Some(draft.parent.as_ref()?.join(name))
    }

    /// What `git init` should be asked for, checked without running anything: the
    /// directory and the options. `Err` says which field is wrong, in a sentence
    /// the dialog can show as it is.
    pub fn init_request(&self) -> Result<(PathBuf, InitOptions), String> {
        let draft = self.init_draft().ok_or_else(|| NO_INIT_DIALOG.to_owned())?;
        let parent = draft
            .parent
            .as_deref()
            .ok_or_else(|| NO_INIT_PARENT.to_owned())?;
        let name = draft.name.trim();
        if let Some(reason) = validate_name(name) {
            return Err(format!(
                "{name:?} is not a name a directory can have: {reason}"
            ));
        }
        let branch = draft.branch.trim();
        // An empty branch is not a name to refuse: it leaves the choice to Git.
        if !branch.is_empty()
            && let Some(reason) = init::validate_branch_name(branch)
        {
            return Err(format!(
                "{branch:?} is not a branch name Git could create: {reason}"
            ));
        }
        let gitignore = INIT_TEMPLATES
            .get(draft.template)
            .map(|(_, content)| *content)
            .unwrap_or_default();
        Ok((
            parent.join(name),
            InitOptions {
                // An empty branch is Git's own default, not a name to refuse.
                branch: (!branch.is_empty()).then(|| branch.to_owned()),
                gitignore: (!gitignore.trim().is_empty()).then(|| gitignore.to_owned()),
            },
        ))
    }

    /// Lands `git init`. On success the repository is added to the book, saved
    /// and selected, and the dialog closes. On refusal the dialog stays open with
    /// Git's words in [`InitDraft::error`], so the user can change the name or the
    /// branch and try again. `false` when no init dialog is open, or Git refused.
    pub fn finish_init(&mut self, result: Result<&InitReport, &InitError>, now: u64) -> bool {
        let Some(Pending::Init(mut draft)) = self.pending.take() else {
            return false;
        };
        // However it went, nothing is in flight any more.
        self.init_in_flight = false;
        match result {
            Ok(report) => {
                let path = report.root.clone();
                self.book.open(path.clone(), now);
                self.save();
                self.rebuild();
                self.select_path(&path);
                true
            }
            Err(error) => {
                draft.error = Some(error.to_string());
                self.pending = Some(Pending::Init(draft));
                false
            }
        }
    }

    /// Whether Git is creating the repository right now, so the dialog can
    /// disable its button. The view sets it around the call to
    /// `pitui_git::desktop::init::init`; a dialog that finished, failed or was
    /// cancelled is never left in flight.
    pub fn init_in_flight(&self) -> bool {
        self.init_in_flight
    }

    /// See [`Manager::init_in_flight`].
    pub fn set_init_in_flight(&mut self, in_flight: bool) {
        self.init_in_flight = in_flight;
    }

    /// The directory to create the repository in.
    pub fn set_init_parent(&mut self, parent: Option<PathBuf>) {
        if let Some(Pending::Init(draft)) = &mut self.pending {
            draft.parent = parent;
            draft.error = None;
        }
    }

    /// The name of the directory to create.
    pub fn set_init_name(&mut self, name: &str) {
        if let Some(Pending::Init(draft)) = &mut self.pending {
            draft.name = name.to_owned();
            draft.error = None;
        }
    }

    /// The initial branch; empty leaves the choice to Git.
    pub fn set_init_branch(&mut self, branch: &str) {
        if let Some(Pending::Init(draft)) = &mut self.pending {
            draft.branch = branch.to_owned();
            draft.error = None;
        }
    }

    /// Which [`INIT_TEMPLATES`] entry the new repository starts with. An index
    /// past the end selects the last one.
    pub fn set_init_template(&mut self, index: usize) {
        if let Some(Pending::Init(draft)) = &mut self.pending {
            draft.template = index.min(INIT_TEMPLATES.len().saturating_sub(1));
            draft.error = None;
        }
    }

    /// Clone…: the dialog, with `parent` as the directory to clone into and
    /// everything else empty. The name comes from the URL until the user types
    /// one; see [`CloneDraft::derived_name`].
    pub fn start_clone(&mut self, parent: Option<PathBuf>) {
        self.pending = Some(Pending::Clone(Box::new(CloneDraft::new(parent))));
    }

    /// The clone dialog's draft, when that is the dialog that is open.
    pub fn clone_draft(&self) -> Option<&CloneDraft> {
        match self.pending.as_ref()? {
            Pending::Clone(draft) => Some(draft),
            _ => None,
        }
    }

    /// The directory to clone into, from the picker.
    pub fn set_clone_parent(&mut self, parent: Option<PathBuf>) {
        if let Some(Pending::Clone(draft)) = &mut self.pending {
            draft.parent = parent;
            draft.error = None;
        }
    }

    /// The URL as typed; the last test and the last refusal were about the
    /// URL before it and go with it.
    pub fn set_clone_url(&mut self, url: &str) {
        if let Some(Pending::Clone(draft)) = &mut self.pending {
            draft.edit_url(url.to_owned());
        }
    }

    /// The name as typed; blank hands the name back to the URL.
    pub fn set_clone_name(&mut self, name: &str) {
        if let Some(Pending::Clone(draft)) = &mut self.pending {
            draft.edit_name(name.to_owned());
        }
    }

    /// Starts the connection test when there is a URL to ask and nothing else
    /// running, and hands the URL over — without the spaces around it — for
    /// the view to run `ls-remote`; `None` when there is nothing to test.
    pub fn clone_test_request(&mut self) -> Option<String> {
        let draft = match &mut self.pending {
            Some(Pending::Clone(draft)) => draft,
            _ => return None,
        };
        if !draft.can_test() {
            return None;
        }
        draft.begin_test();
        Some(draft.url.trim().to_string())
    }

    /// Lands the connection test in the draft; see [`CloneDraft::finish_test`].
    pub fn finish_clone_test(&mut self, result: Result<TestSummary, String>) {
        if let Some(Pending::Clone(draft)) = &mut self.pending {
            draft.finish_test(result);
        }
    }

    /// The folder the clone dialog would create, for the dialog to preview;
    /// `None` when there is nothing to show yet.
    pub fn clone_target(&self) -> Option<PathBuf> {
        self.clone_draft()?.target(remote_ops::default_clone_name)
    }

    /// What `git clone` should be asked for, checked without running anything:
    /// the URL and the directory to create. `Err` names the first field that is
    /// wrong, in a sentence the dialog shows as it is; see
    /// [`CloneDraft::validate`].
    pub fn clone_request(&self) -> Result<(String, PathBuf), String> {
        let draft = self
            .clone_draft()
            .ok_or_else(|| "There is no clone to run.".to_owned())?;
        if draft.phase != ClonePhase::Idle || draft.testing {
            return Err("The clone is waiting for something else to finish.".to_owned());
        }
        let target = draft.validate(
            |url| remote_ops::check_url(url).map_err(|error| error.to_string()),
            remote_ops::default_clone_name,
        )?;
        Ok((draft.url.trim().to_owned(), target))
    }

    /// The activity of the clone the dialog waits for, while it runs.
    pub fn clone_activity(&self) -> Option<ActivityId> {
        self.clone_activity
    }

    /// Records that the clone of activity `id` is running: the draft's phase
    /// says so and its progress line starts empty.
    pub fn set_clone_activity(&mut self, id: Option<ActivityId>) {
        self.clone_activity = id;
        if id.is_some()
            && let Some(Pending::Clone(draft)) = &mut self.pending
        {
            draft.begin_clone();
        }
    }

    /// Git's last line while the clone runs; see [`CloneDraft::progress`].
    pub fn clone_progress(&mut self, line: Option<String>) {
        if let Some(Pending::Clone(draft)) = &mut self.pending
            && let Some(line) = line
        {
            draft.progress(line);
        }
    }

    /// Asks to stop the clone or the test: the phase says so until the answer
    /// lands. `false` when there was nothing to stop; see
    /// [`CloneDraft::request_cancel`].
    pub fn request_clone_cancel(&mut self) -> bool {
        match &mut self.pending {
            Some(Pending::Clone(draft)) => draft.request_cancel(),
            _ => false,
        }
    }

    /// A clone that landed: the repository goes to the front of Recent, the
    /// book is saved, the list selects it and the dialog that asked closes.
    /// The app calls this for every clone, whichever window asked for it, so a
    /// manager window that was closed meanwhile misses nothing.
    pub fn clone_landed(&mut self, path: &Path, now: u64) {
        self.book.open(path.to_path_buf(), now);
        self.save();
        self.rebuild();
        self.select_path(path);
        self.clone_ended(Ok(()));
    }

    /// The clone ended — [`clone_landed`](Self::clone_landed) for one that
    /// went through, this for one that failed or was stopped: nothing is in
    /// flight any more, and a dialog that is still open shows `message` where
    /// the form is, so the user can change the URL and try again.
    pub fn clone_ended(&mut self, result: Result<(), String>) {
        self.clone_activity = None;
        let Some(Pending::Clone(draft)) = &mut self.pending else {
            return;
        };
        if draft.finish_clone(result) {
            self.pending = None;
        }
    }

    /// Why the last save failed, for a banner; `None` when the last save worked,
    /// when the book may not be written at all, or after it was dismissed.
    pub fn save_failure(&self) -> Option<&str> {
        self.save_failure.as_deref()
    }

    /// Dismisses the save failure. The change is still in memory, and the next
    /// save tries again.
    pub fn dismiss_save_failure(&mut self) {
        self.save_failure = None;
    }

    /// The init dialog's draft, when that is the dialog that is open.
    fn init_draft(&self) -> Option<&InitDraft> {
        match self.pending.as_ref()? {
            Pending::Init(draft) => Some(draft),
            _ => None,
        }
    }

    /// Records a change to the book. A book that may not be written is not
    /// written, and then no failure is set either: the notice from loading it
    /// already says why, and a banner on top of it would say it twice.
    fn save(&mut self) {
        if !self.book.writable() {
            return;
        }
        if let Err(error) = self.book.save() {
            let name = self
                .book
                .path()
                .map(display_path)
                .unwrap_or_else(|| "the book".to_owned());
            self.save_failure = Some(format!("{name}: {error}"));
        }
    }

    /// Flattens the book into rows and puts the selection back where it was: on
    /// the same repository or group when it is still listed, on the row nearest
    /// to where it was when it is listed twice, and on the first row when it is
    /// gone.
    fn rebuild(&mut self) {
        let previous = self.selected;
        let anchor = self.anchor();
        self.prune_collapsed();
        self.rows = self.flatten();
        self.set_selected(self.restore(anchor, previous));
    }

    /// The rows for the filter as it stands: the whole list with its sections
    /// while the filter is blank, and only the matching entries otherwise.
    fn flatten(&self) -> Vec<Row> {
        if self.filter_is_empty() {
            let mut rows: Vec<Row> = self
                .book
                .recent(RECENT_LIMIT)
                .into_iter()
                .map(|entry| Row::Recent {
                    path: entry.path().to_path_buf(),
                })
                .collect();
            for group in self.book.groups() {
                self.push_group(group, &[], &mut rows);
            }
            // The entries in no group have no header of their own: they simply
            // follow the groups.
            for entry in self.book.entries_in(None) {
                rows.push(self.entry_row(entry, false));
            }
            rows
        } else {
            self.book
                .filter(&self.filter)
                .into_iter()
                .map(|entry| self.entry_row(entry, true))
                .collect()
        }
    }

    /// [`Manager::flatten`] for one group: its header, then the entries directly
    /// in it, then its subgroups the same way — but only while it is open, since
    /// a closed group is one row.
    fn push_group(&self, group: &Group, prefix: &[String], rows: &mut Vec<Row>) {
        let mut path = prefix.to_vec();
        path.push(group.name().to_owned());
        let expanded = !self.collapsed.contains(&path);
        rows.push(Row::Group {
            path: path.clone(),
            name: group.name().to_owned(),
            expanded,
            count: self.group_count(group, &path),
        });
        if !expanded {
            return;
        }
        for entry in self.book.entries_in(Some(&path)) {
            rows.push(self.entry_row(entry, false));
        }
        for child in group.children() {
            self.push_group(child, &path, rows);
        }
    }

    /// How many repositories sit in the group, directly or in a group below it:
    /// what a header says while it is closed.
    fn group_count(&self, group: &Group, path: &[String]) -> usize {
        let mut count = self.book.entries_in(Some(path)).len();
        let mut child = path.to_vec();
        for subgroup in group.children() {
            child.truncate(path.len());
            child.push(subgroup.name().to_owned());
            count += self.group_count(subgroup, &child);
        }
        count
    }

    /// The row for one entry. Under a filter the group path comes before the
    /// parent directory, because with the headers gone it is the only thing that
    /// says where in the list the repository usually is.
    fn entry_row(&self, entry: &Entry, filtered: bool) -> Row {
        let group = entry.group();
        let parent = entry
            .path()
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(display_path)
            .unwrap_or_default();
        let sub = if group.is_empty() {
            parent
        } else if filtered {
            format!("{} / {parent}", group.join(" / "))
        } else {
            group.join(" / ")
        };
        Row::Entry {
            path: entry.path().to_path_buf(),
            name: self.name_of(entry.path()),
            sub,
            missing: !entry.path().exists(),
        }
    }

    /// What a repository is called on screen: its alias, or the last component of
    /// its path when it has none.
    fn name_of(&self, path: &Path) -> String {
        self.book
            .get(path)
            .and_then(Entry::alias)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| display_path(path))
            })
    }

    /// Forgets the closed groups that no longer exist, so a group that is deleted
    /// and made again starts open like any other.
    fn prune_collapsed(&mut self) {
        self.collapsed.retain(|path| self.book.group_exists(path));
    }

    /// Whether the filter is blank, which is no filter at all.
    fn filter_is_empty(&self) -> bool {
        self.filter.trim().is_empty()
    }

    /// Puts the selection on a row and starts the summary that goes with it: a
    /// new generation whenever the selected repository is not the one the summary
    /// is about.
    fn set_selected(&mut self, index: Option<usize>) {
        self.selected = index;
        let path = self.selected_path().map(|path| path.to_path_buf());
        if self.summary.as_ref().map(|state| state.path.as_path()) != path.as_deref() {
            self.start_summary(path);
        }
    }

    /// Selects the row of `path` — the entry row rather than its Recent twin when
    /// both are listed. A repository that is on no row leaves the selection alone.
    fn select_path(&mut self, path: &Path) {
        let index = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Entry { path: candidate, .. } if candidate == path))
            .or_else(|| self.rows.iter().position(|row| row.path() == Some(path)));
        if let Some(index) = index {
            self.set_selected(Some(index));
        }
    }

    /// Selects the header of the group at `path`, when it is on screen.
    fn select_group(&mut self, path: &[String]) {
        let index = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Group { path: candidate, .. } if candidate == path));
        if let Some(index) = index {
            self.set_selected(Some(index));
        }
    }

    /// The index to select after a rebuild: the row nearest `previous` that still
    /// names what the selection named, the first row when that is gone, and
    /// nothing at all when the list is empty.
    fn restore(&self, anchor: Option<Anchor>, previous: Option<usize>) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        let candidates = match anchor {
            Some(Anchor::Repository(path)) => self.positions_of(|row| row.path() == Some(&path)),
            Some(Anchor::Group(path)) => self.positions_of(
                |row| matches!(row, Row::Group { path: candidate, .. } if candidate == &path),
            ),
            None => Vec::new(),
        };
        match (candidates.first(), previous) {
            // A repository listed twice — Recent and under its group — stays
            // selected where it was.
            (Some(_), Some(previous)) => Some(
                candidates
                    .iter()
                    .copied()
                    .min_by_key(|index| index.abs_diff(previous))
                    .unwrap_or(0),
            ),
            (Some(first), None) => Some(*first),
            (None, _) => Some(0),
        }
    }

    /// The indices of the rows `matches` accepts, ascending.
    fn positions_of(&self, matches: impl Fn(&Row) -> bool) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches(row))
            .map(|(index, _)| index)
            .collect()
    }

    /// What the selected row names, so a rebuild can find it again: a repository
    /// stays selected under its group however the Recent rows move, and a group
    /// header stays selected however its own rows come and go.
    fn anchor(&self) -> Option<Anchor> {
        match self.rows.get(self.selected?)? {
            Row::Recent { path } | Row::Entry { path, .. } => {
                Some(Anchor::Repository(path.clone()))
            }
            Row::Group { path, .. } => Some(Anchor::Group(path.clone())),
        }
    }

    /// Starts the summary of `path`: a new generation, and
    /// [`SummaryStatus::Missing`] without asking Git when the path is not on
    /// disk. `None` drops the summary, which is what selecting a group header
    /// does.
    fn start_summary(&mut self, path: Option<PathBuf>) {
        let Some(path) = path else {
            self.summary = None;
            return;
        };
        self.summary_generation += 1;
        let status = if path.exists() {
            SummaryStatus::Loading
        } else {
            SummaryStatus::Missing
        };
        self.summary = Some(SummaryState {
            path,
            generation: self.summary_generation,
            status,
        });
    }

    /// Sets `checked` on every item that can be added at all.
    fn check_items(&mut self, checked: bool) {
        let Some(Pending::Import(draft)) = &mut self.pending else {
            return;
        };
        for item in &mut draft.items {
            if matches!(item.verdict, ImportVerdict::New) {
                item.checked = checked;
            }
        }
    }

    /// Creates the group the pending dialog names and closes it. A blank name
    /// creates nothing, and neither does a group that is already there. The
    /// selection stays where it was: the new group is a row in the list, not a
    /// repository to open.
    fn create_group(&mut self, parent: Option<&[String]>, name: &str) -> bool {
        let mut path = parent.map(<[String]>::to_vec).unwrap_or_default();
        path.push(name.to_owned());
        if !self.book.create_group(&path) {
            return false;
        }
        self.save();
        self.rebuild();
        true
    }

    /// Forgets a repository: the entry goes, the book is saved, its summary goes
    /// with it, and the selection falls to the entry that took its place. The
    /// directory on disk is not touched.
    fn remove_entry(&mut self, path: &Path) -> bool {
        // Where the entry sat among the entry rows, so the selection falls to the
        // next entry rather than to whatever row ends up on the same index.
        let rank = self.entry_rank(path);
        if !self.book.remove(path) {
            return false;
        }
        self.save();
        if self
            .summary
            .as_ref()
            .is_some_and(|state| state.path == path)
        {
            self.summary = None;
        }
        self.rebuild();
        if let Some(index) = rank.and_then(|rank| self.entry_index(rank)) {
            self.select(index);
        }
        true
    }

    /// Where the entry row of `path` sits among the entry rows, which is also the
    /// rank of the entry that takes its place when it goes.
    fn entry_rank(&self, path: &Path) -> Option<usize> {
        self.positions_of(|row| matches!(row, Row::Entry { .. }))
            .into_iter()
            .position(|index| self.rows[index].path() == Some(path))
    }

    /// The index of the `rank`-th entry row, or of the last one when there are
    /// fewer.
    fn entry_index(&self, rank: usize) -> Option<usize> {
        let entries = self.positions_of(|row| matches!(row, Row::Entry { .. }));
        entries.get(rank).or_else(|| entries.last()).copied()
    }
}

/// Why a directory name cannot be the name of a new repository, or `None` when it
/// can: the rules that keep the name from being read as a path of its own, as an
/// option, or as this directory's parent.
fn validate_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("it is empty");
    }
    if name.chars().any(char::is_control) {
        return Some("it contains a control character");
    }
    // Both platforms' separators, so a name that is one directory here is one
    // everywhere.
    if name.contains('/') || name.contains('\\') {
        return Some("it contains a path separator");
    }
    if name == "." || name == ".." {
        return Some("it is `.` or `..`");
    }
    if name.starts_with('-') {
        return Some("it starts with `-`, which Git would read as an option");
    }
    None
}

/// A group path as the book stores and compares it: every name trimmed, or `None`
/// when any name is blank.
fn normalized(path: &[String]) -> Option<Vec<String>> {
    let names: Vec<String> = path.iter().map(|name| name.trim().to_owned()).collect();
    names.iter().all(|name| !name.is_empty()).then_some(names)
}

/// Every group path in the forest, outermost first, as a list shows them.
fn collect_paths(groups: &[Group], prefix: &[String], out: &mut Vec<Vec<String>>) {
    for group in groups {
        let mut path = prefix.to_vec();
        path.push(group.name().to_owned());
        collect_paths(group.children(), &path, out);
        out.push(path);
    }
}

/// The draft of a scan that came back, with what it found. A repository the book
/// already holds is a duplicate and unchecked: importing it would change nothing,
/// and saying so is better than adding it twice.
fn scan_outcome(
    draft: ImportDraft,
    result: Result<ScanOutcome, ScanError>,
    book: &Book,
) -> ImportDraft {
    let ImportDraft {
        title, generation, ..
    } = draft;
    let mut draft = ImportDraft {
        title,
        items: Vec::new(),
        truncated: false,
        scanning: false,
        error: None,
        generation,
    };
    match result {
        Ok(outcome) => {
            draft.items = outcome
                .hits
                .into_iter()
                .map(|ScanHit { path, .. }| {
                    let verdict = if book.get(&path).is_some() {
                        ImportVerdict::Duplicate
                    } else {
                        ImportVerdict::New
                    };
                    ImportItem {
                        path,
                        checked: matches!(verdict, ImportVerdict::New),
                        verdict,
                    }
                })
                .collect();
            draft.truncated = outcome.truncated;
        }
        Err(error) => draft.error = Some(error.to_string()),
    }
    draft
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use pitui_git::desktop::scan::ScanHitKind;

    use super::*;

    /// A book file with nothing in it, for the tests that need a writable book
    /// and no repositories.
    const EMPTY_BOOK: &str = r#"{"schema_version": 1}"#;

    /// A group path as the UI hands one over.
    fn group_path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    /// A manager over a book that may not be written, so nothing a test does
    /// below reaches the disk. The book comes from a file with a newer
    /// `schema_version`, which is what makes it read-only; the file is gone by
    /// the time anything would look for it, and nothing does.
    fn unsaved() -> Manager {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(&path, r#"{"schema_version": 2}"#).unwrap();
        Manager::new(crate::config::load_from(&path))
    }

    /// A manager over a book read from `json`, in a directory of its own: the
    /// book is writable, so a test can also check what it saves.
    fn from_json(json: &str) -> (Manager, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(&path, json).unwrap();
        (Manager::new(crate::config::load_from(&path)), dir)
    }

    /// A book with a nested group and an entry in every section: `one` at the top
    /// level, `two` under Team, `three` under Team/Core, `four` never opened.
    fn populated() -> Manager {
        let mut manager = unsaved();
        manager.open_path(PathBuf::from("/src/one"), 100);
        manager.open_path(PathBuf::from("/src/two"), 200);
        manager.open_path(PathBuf::from("/src/three"), 300);
        manager.ask_new_group(None);
        manager.set_group_name("Team");
        assert!(manager.confirm_pending());
        manager.ask_new_group(Some(group_path(&["Team"])));
        manager.set_group_name("Core");
        assert!(manager.confirm_pending());
        click(&mut manager, "/src/two");
        assert!(manager.move_selected_to_group(Some(group_path(&["Team"]))));
        click(&mut manager, "/src/three");
        assert!(manager.move_selected_to_group(Some(group_path(&["Team", "Core"]))));
        manager.start_add(vec![
            (PathBuf::from("/src/four"), Ok(())),
            (PathBuf::from("/src/one"), Ok(())),
        ]);
        assert_eq!(manager.import_checked(400), 1);
        click(&mut manager, "/src/one");
        manager
    }

    /// Selects the row of `path` the way a click on the list does: the entry row
    /// when there is one, and its Recent row otherwise.
    fn click(manager: &mut Manager, path: &str) {
        let path = Path::new(path);
        let index = manager
            .rows()
            .iter()
            .position(|row| matches!(row, Row::Entry { path: candidate, .. } if candidate == path))
            .or_else(|| {
                manager
                    .rows()
                    .iter()
                    .position(|row| row.path() == Some(path))
            })
            .unwrap_or_else(|| panic!("{} is on no row", path.display()));
        manager.select(index);
        assert_eq!(manager.selected_path(), Some(path));
    }

    /// The entry row of `path`, for the tests that look at one row.
    fn entry_row<'a>(manager: &'a Manager, path: &str) -> &'a Row {
        manager
            .rows()
            .iter()
            .find(|row| matches!(row, Row::Entry { .. }) && row.path() == Some(Path::new(path)))
            .unwrap_or_else(|| panic!("{} is on no entry row", path))
    }

    /// The name and the subtitle of the entry row of `path`.
    fn label(manager: &Manager, path: &str) -> (String, String) {
        match entry_row(manager, path) {
            Row::Entry { name, sub, .. } => (name.clone(), sub.clone()),
            _ => panic!("expected an entry row"),
        }
    }

    /// Whether the entry row of `path` says the repository is not on disk.
    fn missing(manager: &Manager, path: &str) -> bool {
        match entry_row(manager, path) {
            Row::Entry { missing, .. } => *missing,
            _ => panic!("expected an entry row"),
        }
    }

    /// The init dialog's draft, when that is the dialog that is open.
    fn init_draft(manager: &Manager) -> &InitDraft {
        match manager.pending() {
            Some(Pending::Init(draft)) => draft,
            other => panic!("expected an init dialog, got {other:?}"),
        }
    }

    /// The import dialog's draft, when that is the dialog that is open.
    fn import(manager: &Manager) -> &ImportDraft {
        match manager.pending() {
            Some(Pending::Import(draft)) => draft,
            other => panic!("expected an import dialog, got {other:?}"),
        }
    }

    /// What a scan reports for `paths`, all of them working trees.
    fn outcome_of(paths: &[PathBuf], truncated: bool) -> ScanOutcome {
        ScanOutcome {
            hits: paths
                .iter()
                .map(|path| ScanHit {
                    path: path.clone(),
                    kind: ScanHitKind::Worktree,
                })
                .collect(),
            truncated,
            skipped: 0,
        }
    }

    /// The verdicts of the items the import dialog offers, in order.
    fn verdicts(manager: &Manager) -> Vec<ImportVerdict> {
        import(manager)
            .items
            .iter()
            .map(|item| item.verdict.clone())
            .collect()
    }

    /// Whether every item the import dialog offers is checked, in order.
    fn checked(manager: &Manager) -> Vec<bool> {
        import(manager)
            .items
            .iter()
            .map(|item| item.checked)
            .collect()
    }

    #[test]
    fn an_empty_book_lists_no_row_and_selects_nothing() {
        let mut manager = unsaved();
        assert!(manager.rows().is_empty());
        assert_eq!(manager.selected(), None);
        assert_eq!(manager.selected_path(), None);
        assert_eq!(manager.selected_entry(), None);
        assert_eq!(manager.summary(), None);
        assert_eq!(manager.summary_request(), None);
        assert_eq!(manager.entries_count(), 0);
        assert_eq!(manager.filter(), "");
        // Nothing to select, so nothing moves either.
        manager.select(3);
        assert_eq!(manager.selected(), None);
        assert!(!manager.move_selection(1));
        assert_eq!(manager.selected(), None);
        assert_eq!(manager.open_selected(1), None);
    }

    #[test]
    fn the_list_shows_recent_then_the_groups_then_the_ungrouped_entries() {
        let manager = populated();
        assert_eq!(
            outline(&manager),
            [
                // The newest first, and the repository that was never opened last.
                "recent /src/three",
                "recent /src/two",
                "recent /src/one",
                "recent /src/four",
                // A group counts what sits below it, and lists it while it is open.
                "group Team open 2",
                "entry /src/two | Team | missing",
                "group Team/Core open 1",
                "entry /src/three | Team / Core | missing",
                // The entries in no group have no header of their own.
                "entry /src/one | /src | missing",
                "entry /src/four | /src | missing",
            ]
        );
        // The Recent section repeats repositories, and the count does not.
        assert_eq!(manager.entries_count(), 4);
        assert_eq!(manager.rows().len(), 10);
    }

    #[test]
    fn an_alias_is_the_name_and_the_path_is_what_remains_without_one() {
        let mut manager = populated();
        assert_eq!(
            label(&manager, "/src/one"),
            ("one".to_owned(), "/src".to_owned())
        );
        assert!(manager.set_alias(Path::new("/src/one"), Some("  uno ".to_owned())));
        assert_eq!(
            label(&manager, "/src/one"),
            ("uno".to_owned(), "/src".to_owned())
        );
        // A blank alias takes the alias away again.
        assert!(manager.set_alias(Path::new("/src/one"), Some(" \t ".to_owned())));
        assert_eq!(
            label(&manager, "/src/one"),
            ("one".to_owned(), "/src".to_owned())
        );
        // A repository the book does not hold gets no alias.
        assert!(!manager.set_alias(Path::new("/src/nope"), Some("no".to_owned())));
    }

    #[test]
    fn a_repository_on_disk_is_not_missing() {
        let dir = tempfile::tempdir().unwrap();
        let mut manager = unsaved();
        let path = dir.path().join("kit");
        std::fs::create_dir(&path).unwrap();
        let path = path.to_string_lossy().into_owned();
        manager.open_path(PathBuf::from(&path), 1);
        assert!(!missing(&manager, &path));
        assert_eq!(
            label(&manager, &path),
            ("kit".to_owned(), display_path(dir.path()))
        );
        // Every path the other tests use is not on disk, and the row says so.
        assert!(missing(&populated(), "/src/one"));
    }

    #[test]
    fn recent_shows_at_most_the_limit_and_the_newest_first() {
        let mut manager = unsaved();
        for index in 1..=7_u64 {
            manager.open_path(PathBuf::from(format!("/src/{index}")), index);
        }
        let recent: Vec<&Path> = manager
            .rows()
            .iter()
            .take_while(|row| matches!(row, Row::Recent { .. }))
            .filter_map(Row::path)
            .collect();
        assert_eq!(recent.len(), RECENT_LIMIT);
        assert_eq!(
            recent,
            [
                Path::new("/src/7"),
                Path::new("/src/6"),
                Path::new("/src/5"),
                Path::new("/src/4"),
                Path::new("/src/3"),
            ]
        );
    }

    #[test]
    fn a_filter_lists_only_the_matching_entries_without_the_sections() {
        let mut manager = populated();
        manager.set_filter("TWO");
        assert_eq!(manager.filter(), "TWO");
        assert_eq!(
            outline(&manager),
            ["entry /src/two | Team / /src | missing"],
        );
        // An alias is matched without regard to case, and the group path too.
        manager.set_alias(Path::new("/src/one"), Some("Launcher".to_owned()));
        manager.set_filter("launcher");
        assert_eq!(outline(&manager), ["entry /src/one | /src | missing"]);
        manager.set_filter("TEAM/CORE");
        assert_eq!(
            outline(&manager),
            ["entry /src/three | Team / Core / /src | missing"]
        );
        // Nothing matched: no row, and no selection.
        manager.set_filter("nothing");
        assert!(manager.rows().is_empty());
        assert_eq!(manager.selected(), None);
        assert_eq!(manager.summary(), None);
    }

    #[test]
    fn a_blank_filter_is_no_filter() {
        let mut manager = populated();
        let whole_list = outline(&manager);
        manager.set_filter("  \t ");
        assert_eq!(outline(&manager), whole_list);
    }

    #[test]
    fn the_selection_follows_the_same_repository_across_a_rebuild() {
        let mut manager = populated();
        click(&mut manager, "/src/two");
        // The entry row under Team, not its Recent twin.
        assert_eq!(manager.selected(), Some(5));
        // A change that moves the Recent rows leaves the selection alone.
        assert!(manager.rename_group(&group_path(&["Team"]), "Dev"));
        assert_eq!(manager.selected_path(), Some(Path::new("/src/two")));
        assert_eq!(
            label(&manager, "/src/two"),
            ("two".to_owned(), "Dev".to_owned())
        );
        // And so does one that adds a repository above it.
        manager.open_path(PathBuf::from("/src/fresh"), 500);
        click(&mut manager, "/src/two");
        assert_eq!(manager.selected_path(), Some(Path::new("/src/two")));
    }

    #[test]
    fn a_repository_that_leaves_the_list_hands_the_selection_to_the_first_row() {
        let mut manager = populated();
        click(&mut manager, "/src/three");
        manager.set_filter("three");
        assert_eq!(manager.selected_path(), Some(Path::new("/src/three")));
        // The filter no longer matches, so the first row takes over.
        manager.set_filter("two");
        assert_eq!(manager.selected(), Some(0));
        assert_eq!(manager.selected_path(), Some(Path::new("/src/two")));
    }

    #[test]
    fn selecting_past_the_end_lands_on_the_last_row() {
        let mut manager = populated();
        manager.select(99);
        assert_eq!(manager.selected(), Some(manager.rows().len() - 1));
        manager.select(0);
        assert_eq!(manager.selected(), Some(0));
    }

    #[test]
    fn moving_the_selection_clamps_at_both_ends_and_says_whether_it_moved() {
        let mut manager = populated();
        manager.select(0);
        assert!(!manager.move_selection(-1));
        assert_eq!(manager.selected(), Some(0));
        assert!(manager.move_selection(1));
        assert_eq!(manager.selected(), Some(1));
        // A long way past the end is the end.
        assert!(manager.move_selection(100));
        let last = manager.rows().len() - 1;
        assert_eq!(manager.selected(), Some(last));
        assert!(!manager.move_selection(1));
        assert!(manager.move_selection(-4));
        assert_eq!(manager.selected(), Some(last - 4));
    }

    #[test]
    fn selecting_a_group_header_selects_no_repository() {
        let mut manager = populated();
        click(&mut manager, "/src/two");
        assert!(manager.summary().is_some());
        manager.select(4);
        assert_eq!(
            manager.selected_path(),
            None,
            "a group header is not a repository"
        );
        assert_eq!(manager.selected_entry(), None);
        assert_eq!(manager.summary(), None);
        assert_eq!(manager.summary_request(), None);
        // Opening what a header selects opens nothing.
        assert_eq!(manager.open_selected(900), None);
    }

    /// The list as short strings, so a whole listing can be asserted at once.
    fn outline(manager: &Manager) -> Vec<String> {
        manager
            .rows()
            .iter()
            .map(|row| match row {
                Row::Recent { path } => format!("recent {}", display_path(path)),
                Row::Group {
                    path,
                    expanded,
                    count,
                    ..
                } => format!(
                    "group {} {} {count}",
                    path.join("/"),
                    if *expanded { "open" } else { "closed" }
                ),
                Row::Entry {
                    path, sub, missing, ..
                } => format!(
                    "entry {} | {sub}{}",
                    display_path(path),
                    if *missing { " | missing" } else { "" }
                ),
            })
            .collect()
    }

    /// A summary as Git reports one for `root`, with nothing much in it.
    fn summary_of(root: &Path) -> RepoSummary {
        RepoSummary {
            root: root.to_path_buf(),
            is_bare: false,
            branch: None,
            detached: None,
            unborn: true,
            upstream: None,
            remote: None,
            changed: Some(0),
            commit_count: None,
            size_bytes: Some(0),
            latest_commit: None,
            first_commit: None,
            branches: Vec::new(),
            tags: Vec::new(),
            readme: None,
        }
    }

    #[test]
    fn closing_a_group_leaves_its_header_and_takes_the_selection() {
        let mut manager = populated();
        click(&mut manager, "/src/two");
        manager.toggle_group(&group_path(&["Team"]));
        assert_eq!(
            outline(&manager),
            [
                "recent /src/three",
                "recent /src/two",
                "recent /src/one",
                "recent /src/four",
                // One row now, counting its subgroup's entries with its own.
                "group Team closed 2",
                "entry /src/one | /src | missing",
                "entry /src/four | /src | missing",
            ]
        );
        // The repository that was selected is not on screen, so its group is.
        assert_eq!(manager.selected(), Some(4));
        assert!(matches!(
            manager.rows()[4],
            Row::Group { ref path, expanded: false, count: 2, .. } if *path == group_path(&["Team"])
        ));
        assert_eq!(manager.selected_path(), None);
        assert_eq!(manager.summary(), None);
        // Opening the group again keeps the selection on its header.
        manager.toggle_group(&group_path(&["Team"]));
        assert_eq!(manager.selected(), Some(4));
        assert!(matches!(
            manager.rows()[4],
            Row::Group { expanded: true, .. }
        ));
        assert_eq!(manager.selected_path(), None);
    }

    #[test]
    fn closing_a_group_the_selection_is_outside_keeps_the_selection() {
        let mut manager = populated();
        click(&mut manager, "/src/two");
        manager.toggle_group(&group_path(&["Team", "Core"]));
        assert_eq!(manager.selected_path(), Some(Path::new("/src/two")));
        assert_eq!(
            outline(&manager)[5..7],
            [
                "entry /src/two | Team | missing",
                "group Team/Core closed 1",
            ]
        );
        // A blank name on the way addresses no group, so nothing happens.
        let before = outline(&manager);
        manager.toggle_group(&group_path(&["Team", " "]));
        assert_eq!(outline(&manager), before);
    }

    #[test]
    fn every_group_can_be_closed_at_once_and_opened_again() {
        let mut manager = populated();
        let whole_list = outline(&manager);
        click(&mut manager, "/src/two");
        manager.collapse_all();
        assert_eq!(
            outline(&manager),
            [
                "recent /src/three",
                "recent /src/two",
                "recent /src/one",
                "recent /src/four",
                "group Team closed 2",
                "entry /src/one | /src | missing",
                "entry /src/four | /src | missing",
            ]
        );
        // The repository is still on screen, in the Recent section, so it stays
        // selected.
        assert_eq!(manager.selected_path(), Some(Path::new("/src/two")));
        // Opening the outer group shows the inner one, still closed.
        manager.toggle_group(&group_path(&["Team"]));
        assert_eq!(
            outline(&manager)[4..8],
            [
                "group Team open 2",
                "entry /src/two | Team | missing",
                "group Team/Core closed 1",
                "entry /src/one | /src | missing",
            ]
        );
        manager.expand_all();
        assert_eq!(outline(&manager), whole_list);
    }

    #[test]
    fn an_empty_group_is_a_row_that_counts_nothing() {
        let mut manager = unsaved();
        manager.open_path(PathBuf::from("/src/one"), 1);
        manager.ask_new_group(None);
        manager.set_group_name("Empty");
        assert!(manager.confirm_pending());
        assert_eq!(
            outline(&manager),
            [
                "recent /src/one",
                "group Empty open 0",
                "entry /src/one | /src | missing",
            ]
        );
    }

    #[test]
    fn selecting_a_repository_that_is_on_disk_asks_for_its_summary() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        let mut manager = unsaved();
        assert!(manager.open_path(kit.clone(), 1).summary_needed);
        let state = manager.summary().unwrap();
        assert_eq!(state.path, kit);
        assert_eq!(state.status, SummaryStatus::Loading);
        assert_eq!(manager.summary_request(), Some((kit, 1)));
    }

    #[test]
    fn a_repository_that_is_not_on_disk_is_missing_and_asks_for_nothing() {
        let manager = populated();
        assert_eq!(
            manager.summary().unwrap().status,
            SummaryStatus::Missing,
            "no Git is run for a repository that is not there"
        );
        assert_eq!(manager.summary_request(), None);
    }

    #[test]
    fn an_answer_with_the_current_generation_and_path_lands() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        let mut manager = unsaved();
        manager.open_path(kit.clone(), 1);
        let (path, generation) = manager.summary_request().unwrap();
        assert!(manager.apply_summary(path, generation, Ok(summary_of(&kit))));
        assert_eq!(
            manager.summary().unwrap().status,
            SummaryStatus::Loaded(Arc::new(summary_of(&kit)))
        );
        // Answered, so nothing is wanted any more.
        assert_eq!(manager.summary_request(), None);
        // A second answer to the same generation changes nothing.
        assert!(!manager.apply_summary(kit.clone(), generation, Ok(summary_of(&kit))));
    }

    #[test]
    fn an_answer_to_an_earlier_selection_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        let other = dir.path().join("other");
        std::fs::create_dir(&kit).unwrap();
        std::fs::create_dir(&other).unwrap();
        let mut manager = unsaved();
        manager.open_path(kit.clone(), 1);
        let (first_path, first) = manager.summary_request().unwrap();
        manager.open_path(other.clone(), 2);
        let (second_path, second) = manager.summary_request().unwrap();
        assert_ne!(first, second);
        assert_eq!(second_path, other);
        // The slow repository answers now, after the selection moved on.
        assert!(!manager.apply_summary(first_path, first, Ok(summary_of(&kit))));
        let state = manager.summary().unwrap();
        assert_eq!(state.path, other);
        assert_eq!(state.status, SummaryStatus::Loading);
        // The right path with the wrong generation, and the other way round.
        assert!(!manager.apply_summary(other.clone(), first, Ok(summary_of(&other))));
        assert!(!manager.apply_summary(kit.clone(), second, Ok(summary_of(&kit))));
        assert!(manager.apply_summary(other.clone(), second, Ok(summary_of(&other))));
    }

    #[test]
    fn a_refused_summary_keeps_what_git_said() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        let mut manager = unsaved();
        manager.open_path(kit.clone(), 1);
        let (path, generation) = manager.summary_request().unwrap();
        let failure = GitFailure::new("git status", "fatal: not a git repository");
        assert!(manager.apply_summary(path, generation, Err(failure)));
        assert_eq!(
            manager.summary().unwrap().status,
            SummaryStatus::Failed("git status: fatal: not a git repository".to_owned())
        );
        // A refusal is an answer: nothing is wanted for that generation, and a
        // late success cannot replace it.
        assert_eq!(manager.summary_request(), None);
        assert!(!manager.apply_summary(kit.clone(), generation, Ok(summary_of(&kit))));
    }

    #[test]
    fn refreshing_asks_again_with_a_new_generation() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        let mut manager = unsaved();
        manager.open_path(kit.clone(), 1);
        let (_, first) = manager.summary_request().unwrap();
        assert!(manager.apply_summary(kit.clone(), first, Ok(summary_of(&kit))));
        manager.refresh_summary();
        assert_eq!(manager.summary_request(), Some((kit.clone(), first + 1)));
        assert!(matches!(
            manager.summary().unwrap().status,
            SummaryStatus::Loading
        ));
        // The answer to the generation before is dropped.
        assert!(!manager.apply_summary(kit.clone(), first, Ok(summary_of(&kit))));
        assert!(manager.apply_summary(kit.clone(), first + 1, Ok(summary_of(&kit))));
    }

    #[test]
    fn a_repository_that_vanished_from_disk_becomes_missing() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        let mut manager = unsaved();
        manager.open_path(kit.clone(), 1);
        assert!(manager.summary_request().is_some());
        std::fs::remove_dir(&kit).unwrap();
        manager.refresh_summary();
        assert_eq!(manager.summary().unwrap().status, SummaryStatus::Missing);
        assert_eq!(manager.summary_request(), None);
        // Leaving and coming back says the same.
        manager.set_filter("nothing");
        assert_eq!(manager.summary(), None);
        manager.set_filter("kit");
        assert_eq!(manager.summary().unwrap().status, SummaryStatus::Missing);
        assert!(missing(&manager, &display_path(&kit)));
    }

    #[test]
    fn locating_a_missing_repository_points_its_entry_at_the_new_place() {
        let dir = tempfile::tempdir().unwrap();
        let (mut manager, book_dir) = from_json(
            r#"{"schema_version": 1, "groups": [{"name": "Work", "children": []}],
                "repositories": [
                {"path": "/src/kit", "alias": "kit", "group": ["Work"], "added_at": 10, "last_opened_at": 100, "open_count": 2},
                {"path": "/src/other", "added_at": 20, "last_opened_at": 90, "open_count": 1}
            ]}"#,
        );
        click(&mut manager, "/src/kit");
        assert_eq!(manager.summary().unwrap().status, SummaryStatus::Missing);
        let found = dir.path().join("kit");
        std::fs::create_dir(&found).unwrap();
        assert!(manager.relocate(Path::new("/src/kit"), found.clone()));
        // Everything about the entry but its path is as it was.
        let entry = manager.book().get(&found).unwrap();
        assert_eq!(entry.alias(), Some("kit"));
        assert_eq!(entry.group(), ["Work"]);
        assert_eq!(entry.added_at(), Some(10));
        assert_eq!(entry.last_opened_at(), Some(100));
        assert_eq!(entry.open_count(), 2);
        assert!(manager.book().get(Path::new("/src/kit")).is_none());
        // The relocated repository is selected where the old one was, is no
        // longer missing, and its summary is asked for.
        assert_eq!(manager.selected_path(), Some(found.as_path()));
        assert!(!missing(&manager, &display_path(&found)));
        assert_eq!(manager.summary().unwrap().status, SummaryStatus::Loading);
        assert!(manager.summary_request().is_some());
        // And the book on disk has the new path.
        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(book_dir.path().join("repositories.json")).unwrap(),
        )
        .unwrap();
        let paths: Vec<&str> = saved["repositories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert!(paths.contains(&found.to_str().unwrap()), "{saved}");
        assert!(!paths.contains(&"/src/kit"), "{saved}");
        // Onto a path the book already holds, or from one it does not: nothing.
        assert!(!manager.relocate(Path::new("/src/kit"), PathBuf::from("/src/other")));
        assert!(!manager.relocate(&found, PathBuf::from("/src/other")));
        assert_eq!(manager.book().len(), 2);
        assert!(manager.book().get(&found).is_some());
    }

    #[test]
    fn opening_bumps_the_book_saves_it_and_puts_the_repository_in_front() {
        let (mut manager, dir) = from_json(
            r#"{"schema_version": 1, "repositories": [
                {"path": "/src/one", "added_at": 10, "last_opened_at": 100, "open_count": 1},
                {"path": "/src/two", "added_at": 20, "last_opened_at": 200, "open_count": 3}
            ]}"#,
        );
        assert!(manager.writable());
        click(&mut manager, "/src/one");
        let request = manager.open_selected(500).unwrap();
        assert_eq!(request.path, PathBuf::from("/src/one"));
        // The path is not on disk, so there is no summary to fetch.
        assert!(!request.summary_needed);
        let entry = manager.book().get(Path::new("/src/one")).unwrap();
        assert_eq!(entry.last_opened_at(), Some(500));
        assert_eq!(entry.open_count(), 2);
        assert_eq!(entry.added_at(), Some(10));
        // The Recent section has the repository that was just opened in front.
        assert_eq!(
            outline(&manager)[..2],
            ["recent /src/one", "recent /src/two"]
        );
        // And the file on disk says what happened.
        let saved = std::fs::read_to_string(dir.path().join("repositories.json")).unwrap();
        assert!(saved.contains("\"open_count\": 2"), "{saved}");
        assert!(saved.contains("\"last_opened_at\": 500"), "{saved}");
    }

    #[test]
    fn opening_a_repository_the_book_has_not_seen_adds_it() {
        let (mut manager, _dir) = from_json(EMPTY_BOOK);
        let request = manager.open_path(PathBuf::from("/src/fresh"), 300);
        assert_eq!(request.path, PathBuf::from("/src/fresh"));
        assert!(!request.summary_needed);
        let entry = manager.book().get(Path::new("/src/fresh")).unwrap();
        assert_eq!(entry.open_count(), 1);
        assert_eq!(entry.added_at(), Some(300));
        assert_eq!(manager.selected_path(), Some(Path::new("/src/fresh")));
        assert_eq!(manager.entries_count(), 1);
    }

    #[test]
    fn a_main_window_open_is_recorded_without_moving_the_selection() {
        let (mut manager, _dir) = from_json(
            r#"{"schema_version": 1, "repositories": [
                {"path": "/src/one", "added_at": 10, "last_opened_at": 100, "open_count": 1},
                {"path": "/src/two", "added_at": 20, "last_opened_at": 200, "open_count": 1}
            ]}"#,
        );
        click(&mut manager, "/src/one");
        manager.record_open(PathBuf::from("/src/three"), 300);
        // The new repository is in the book, in front of Recent, and the one
        // that was selected still is.
        assert_eq!(manager.selected_path(), Some(Path::new("/src/one")));
        assert_eq!(
            outline(&manager)[..2],
            ["recent /src/three", "recent /src/two"]
        );
        let entry = manager.book().get(Path::new("/src/three")).unwrap();
        assert_eq!(entry.open_count(), 1);
        assert_eq!(entry.last_opened_at(), Some(300));
        // Opening one the book knows bumps it, as the manager's own open does.
        manager.record_open(PathBuf::from("/src/two"), 400);
        let entry = manager.book().get(Path::new("/src/two")).unwrap();
        assert_eq!(entry.open_count(), 2);
        assert_eq!(entry.last_opened_at(), Some(400));
        assert_eq!(manager.selected_path(), Some(Path::new("/src/one")));
    }

    #[test]
    fn opening_the_repository_that_is_already_selected_asks_for_no_new_summary() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        let mut manager = unsaved();
        assert!(manager.open_path(kit.clone(), 1).summary_needed);
        let (_, generation) = manager.summary_request().unwrap();
        assert!(manager.apply_summary(kit.clone(), generation, Ok(summary_of(&kit))));
        // Opening it again moves nothing, so the summary that arrived stays.
        assert!(!manager.open_selected(2).unwrap().summary_needed);
        assert_eq!(
            manager.summary().unwrap().status,
            SummaryStatus::Loaded(Arc::new(summary_of(&kit)))
        );
        assert_eq!(manager.book().get(&kit).unwrap().open_count(), 2);
    }

    #[test]
    fn dropping_folders_opens_the_first_of_them() {
        let (mut manager, _dir) = from_json(EMPTY_BOOK);
        let request = manager
            .dropped(
                vec![PathBuf::from("/src/first"), PathBuf::from("/src/second")],
                100,
            )
            .unwrap();
        assert_eq!(request.path, PathBuf::from("/src/first"));
        assert_eq!(manager.entries_count(), 1);
        assert_eq!(manager.book().get(Path::new("/src/second")), None);
        assert_eq!(manager.selected_path(), Some(Path::new("/src/first")));
        // Nothing dropped, nothing opened.
        assert_eq!(manager.dropped(Vec::new(), 100), None);
    }

    #[test]
    fn removing_a_repository_asks_first_and_leaves_the_directory_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let kit = dir.path().join("kit");
        std::fs::create_dir(&kit).unwrap();
        std::fs::write(kit.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let kit = kit.to_string_lossy().into_owned();
        let mut manager = unsaved();
        manager.open_path(PathBuf::from(&kit), 1);
        manager.set_alias(Path::new(&kit), Some("kit alias".to_owned()));
        manager.ask_remove(Path::new(&kit));
        assert_eq!(
            manager.pending(),
            Some(&Pending::Remove {
                path: PathBuf::from(&kit),
                name: "kit alias".to_owned(),
            }),
            "the dialog calls the repository what the list calls it"
        );
        // Nothing has happened yet: the book and the disk both still have it.
        assert_eq!(manager.entries_count(), 1);
        assert!(Path::new(&kit).join("HEAD").is_file());
        // Cancelling keeps it.
        manager.cancel_pending();
        assert_eq!(manager.pending(), None);
        assert_eq!(manager.entries_count(), 1);
        // Confirming forgets the entry, and only the entry.
        manager.ask_remove(Path::new(&kit));
        assert!(manager.confirm_pending());
        assert_eq!(manager.pending(), None);
        assert_eq!(manager.entries_count(), 0);
        assert!(manager.rows().is_empty());
        assert_eq!(manager.selected(), None);
        assert_eq!(manager.summary(), None);
        assert!(
            Path::new(&kit).join("HEAD").is_file(),
            "removing a repository is not deleting it"
        );
        // Confirming with no dialog open does nothing at all.
        assert!(!manager.confirm_pending());
    }

    #[test]
    fn removing_the_selection_hands_it_to_the_next_entry() {
        let mut manager = unsaved();
        manager.open_path(PathBuf::from("/src/one"), 1);
        manager.open_path(PathBuf::from("/src/two"), 2);
        manager.open_path(PathBuf::from("/src/three"), 3);
        click(&mut manager, "/src/one");
        manager.ask_remove(Path::new("/src/one"));
        assert!(manager.confirm_pending());
        assert_eq!(manager.selected_path(), Some(Path::new("/src/two")));
        // The last entry goes, and the one before it takes over.
        click(&mut manager, "/src/three");
        manager.ask_remove(Path::new("/src/three"));
        assert!(manager.confirm_pending());
        assert_eq!(manager.selected_path(), Some(Path::new("/src/two")));
        // Removing the last repository leaves nothing selected.
        manager.ask_remove(Path::new("/src/two"));
        assert!(manager.confirm_pending());
        assert_eq!(manager.selected(), None);
        assert!(manager.rows().is_empty());
    }

    #[test]
    fn creating_a_group_needs_a_name_and_builds_it_under_its_parent() {
        let mut manager = unsaved();
        manager.ask_new_group(None);
        assert_eq!(
            manager.pending(),
            Some(&Pending::NewGroup {
                parent: None,
                name: String::new(),
            })
        );
        manager.set_group_name("  Team ");
        assert!(manager.confirm_pending());
        assert_eq!(manager.pending(), None);
        assert!(manager.book().group_exists(&group_path(&["Team"])));
        // A blank name creates nothing, and the dialog closes all the same.
        manager.ask_new_group(Some(group_path(&["Team"])));
        manager.set_group_name("   ");
        assert!(!manager.confirm_pending());
        assert_eq!(manager.pending(), None);
        assert_eq!(manager.book().groups()[0].children().len(), 0);
        // Nor does a group that is already there.
        manager.ask_new_group(None);
        manager.set_group_name("Team");
        assert!(!manager.confirm_pending());
        assert_eq!(manager.book().groups().len(), 1);
        // A subgroup goes under its parent.
        manager.ask_new_group(Some(group_path(&["Team"])));
        manager.set_group_name("Core");
        assert!(manager.confirm_pending());
        assert!(manager.book().group_exists(&group_path(&["Team", "Core"])));
        // Cancelling the dialog creates nothing.
        manager.ask_new_group(None);
        manager.set_group_name("Nope");
        manager.cancel_pending();
        assert_eq!(manager.pending(), None);
        assert!(!manager.book().group_exists(&group_path(&["Nope"])));
    }

    #[test]
    fn renaming_a_group_keeps_its_subgroup_closed() {
        let mut manager = populated();
        manager.toggle_group(&group_path(&["Team", "Core"]));
        assert!(manager.rename_group(&group_path(&["Team"]), " Dev "));
        assert_eq!(
            outline(&manager)[4..8],
            [
                "group Dev open 2",
                "entry /src/two | Dev | missing",
                "group Dev/Core closed 1",
                "entry /src/one | /src | missing",
            ]
        );
        // A blank name and a group that is not there are refused.
        assert!(!manager.rename_group(&group_path(&["Dev"]), "  "));
        assert!(!manager.rename_group(&group_path(&["Nope"]), "Other"));
        // So is a name a sibling already has.
        manager.ask_new_group(None);
        manager.set_group_name("Other");
        assert!(manager.confirm_pending());
        assert!(!manager.rename_group(&group_path(&["Dev"]), "Other"));
        assert!(manager.book().group_exists(&group_path(&["Dev"])));
    }

    #[test]
    fn deleting_a_group_moves_its_entries_up_and_loses_nothing() {
        let mut manager = populated();
        assert!(manager.delete_group(&group_path(&["Team", "Core"])));
        assert!(!manager.book().group_exists(&group_path(&["Team", "Core"])));
        assert_eq!(
            manager.book().get(Path::new("/src/three")).unwrap().group(),
            ["Team"].as_slice()
        );
        assert_eq!(manager.entries_count(), 4);
        assert_eq!(
            outline(&manager)[4..],
            [
                "group Team open 2",
                "entry /src/two | Team | missing",
                "entry /src/three | Team | missing",
                "entry /src/one | /src | missing",
                "entry /src/four | /src | missing",
            ]
        );
        // A top-level group's entries are left in no group at all.
        assert!(manager.delete_group(&group_path(&["Team"])));
        assert_eq!(
            manager.book().get(Path::new("/src/two")).unwrap().group(),
            &[] as &[String]
        );
        assert_eq!(manager.entries_count(), 4);
        assert_eq!(manager.book().groups().len(), 0);
        // A group that is not there is refused.
        assert!(!manager.delete_group(&group_path(&["Team"])));
    }

    #[test]
    fn the_selected_repository_moves_into_a_group_and_out_again() {
        let mut manager = populated();
        click(&mut manager, "/src/one");
        assert!(manager.move_selected_to_group(Some(group_path(&["Team", "Core"]))));
        assert_eq!(
            manager.book().get(Path::new("/src/one")).unwrap().group(),
            ["Team", "Core"].as_slice()
        );
        assert_eq!(
            label(&manager, "/src/one"),
            ("one".to_owned(), "Team / Core".to_owned())
        );
        assert!(manager.move_selected_to_group(None));
        assert_eq!(
            manager.book().get(Path::new("/src/one")).unwrap().group(),
            &[] as &[String]
        );
        // A group that is not there is refused, and so is no selection at all.
        assert!(!manager.move_selected_to_group(Some(group_path(&["Nope"]))));
        manager.select(4);
        assert_eq!(manager.selected_path(), None);
        assert!(!manager.move_selected_to_group(Some(group_path(&["Team"]))));
    }

    #[test]
    fn source_roots_are_registered_and_forgotten_and_saved() {
        let (mut manager, dir) = from_json(EMPTY_BOOK);
        assert!(manager.add_source_root(PathBuf::from("/Users/me/src")));
        assert!(!manager.add_source_root(PathBuf::from("/Users/me/src")));
        assert!(manager.add_source_root(PathBuf::from("/opt/work")));
        assert_eq!(
            manager.book().source_roots(),
            [Path::new("/Users/me/src"), Path::new("/opt/work")]
        );
        let saved = std::fs::read_to_string(dir.path().join("repositories.json")).unwrap();
        assert!(saved.contains("\"/opt/work\""), "{saved}");
        assert!(manager.remove_source_root(Path::new("/Users/me/src")));
        assert!(!manager.remove_source_root(Path::new("/Users/me/src")));
        assert_eq!(manager.book().source_roots(), [Path::new("/opt/work")]);
        // The directory itself is not this module's to touch.
        assert_eq!(
            manager.book().path(),
            Some(dir.path().join("repositories.json").as_path())
        );
    }

    #[test]
    fn a_read_only_book_changes_in_memory_and_never_reports_a_failed_save() {
        let mut manager = unsaved();
        manager.open_path(PathBuf::from("/src/one"), 1);
        manager.set_alias(Path::new("/src/one"), Some("one".to_owned()));
        assert!(!manager.writable());
        assert_eq!(manager.save_failure(), None);
        assert_eq!(manager.entries_count(), 1);
        assert_eq!(
            manager.book().get(Path::new("/src/one")).unwrap().alias(),
            Some("one")
        );
    }

    #[test]
    fn a_failed_save_names_the_file_and_can_be_dismissed() {
        let (mut manager, dir) = from_json(EMPTY_BOOK);
        // A directory where the file was: the save cannot rename over it.
        let path = dir.path().join("repositories.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        manager.open_path(PathBuf::from("/src/one"), 1);
        let failure = manager.save_failure().unwrap().to_owned();
        assert!(failure.contains("repositories.json"), "{failure}");
        // The change itself is still in memory, and only the report goes away.
        assert_eq!(manager.entries_count(), 1);
        manager.dismiss_save_failure();
        assert_eq!(manager.save_failure(), None);
    }

    #[test]
    fn the_init_dialog_starts_empty_and_has_no_target() {
        let mut manager = unsaved();
        manager.start_init(None);
        assert_eq!(
            manager.pending(),
            Some(&Pending::Init(Box::new(InitDraft {
                parent: None,
                name: String::new(),
                branch: String::new(),
                template: 0,
                error: None,
            })))
        );
        assert_eq!(manager.init_target(), None);
        assert_eq!(
            manager.init_request().unwrap_err(),
            "Choose a directory to create the repository in"
        );
        // With no dialog open there is no request either.
        manager.cancel_pending();
        assert_eq!(
            manager.init_request().unwrap_err(),
            "No repository is being created"
        );
        assert_eq!(manager.init_target(), None);
    }

    #[test]
    fn the_init_target_is_the_parent_and_the_trimmed_name() {
        let mut manager = unsaved();
        manager.start_init(Some(PathBuf::from("/Users/me/src")));
        manager.set_init_name("  kit  ");
        assert_eq!(
            manager.init_target(),
            Some(PathBuf::from("/Users/me/src/kit"))
        );
        assert_eq!(
            manager.init_request().unwrap(),
            (
                PathBuf::from("/Users/me/src/kit"),
                InitOptions {
                    branch: None,
                    gitignore: None,
                }
            )
        );
    }

    #[test]
    fn a_name_a_directory_cannot_have_makes_no_target() {
        let mut manager = unsaved();
        manager.start_init(Some(PathBuf::from("/Users/me/src")));
        for (name, reason) in [
            ("", "it is empty"),
            ("kit/sub", "it contains a path separator"),
            ("kit\\sub", "it contains a path separator"),
            (".", "it is `.` or `..`"),
            ("..", "it is `.` or `..`"),
            (
                "-kit",
                "it starts with `-`, which Git would read as an option",
            ),
            ("ki\nt", "it contains a control character"),
        ] {
            manager.set_init_name(name);
            assert_eq!(manager.init_target(), None, "{name:?}");
            let error = manager.init_request().unwrap_err();
            assert!(
                error.contains(&format!(
                    "{name:?} is not a name a directory can have: {reason}"
                )),
                "{error}"
            );
        }
    }

    #[test]
    fn a_branch_git_cannot_create_is_refused_before_git_runs() {
        let mut manager = unsaved();
        manager.start_init(Some(PathBuf::from("/Users/me/src")));
        manager.set_init_name("kit");
        manager.set_init_branch("ma in");
        let error = manager.init_request().unwrap_err();
        assert!(
            error.contains("\"ma in\" is not a branch name Git could create"),
            "{error}"
        );
        assert!(error.contains("whitespace"), "{error}");
        for (branch, reason) in [
            ("-main", "it starts with `-`"),
            ("main.", "it ends with `.`"),
            ("@", "it is `@`, which Git reads as `HEAD`"),
        ] {
            manager.set_init_branch(branch);
            let error = manager.init_request().unwrap_err();
            assert!(error.contains(reason), "{branch:?} → {error}");
        }
        // An empty branch is Git's own default, and a good one is passed on,
        // trimmed like the name.
        manager.set_init_branch("   ");
        assert_eq!(manager.init_request().unwrap().1.branch, None);
        manager.set_init_branch(" feature/auth ");
        assert_eq!(
            manager.init_request().unwrap().1.branch,
            Some("feature/auth".to_owned())
        );
    }

    #[test]
    fn the_selected_template_decides_the_gitignore() {
        let mut manager = unsaved();
        manager.start_init(Some(PathBuf::from("/Users/me/src")));
        manager.set_init_name("kit");
        assert_eq!(INIT_TEMPLATES.len(), 7);
        for (index, (_, content)) in INIT_TEMPLATES.iter().enumerate() {
            manager.set_init_template(index);
            assert_eq!(
                manager.init_request().unwrap().1.gitignore.as_deref(),
                (!content.is_empty()).then_some(*content),
                "{index}"
            );
        }
        // An index past the end is the last template.
        manager.set_init_template(99);
        assert_eq!(
            manager.init_request().unwrap().1.gitignore.as_deref(),
            Some("/bin/\n/dist/\n")
        );
    }

    #[test]
    fn a_finished_init_adds_the_repository_and_selects_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut manager, book_dir) = from_json(EMPTY_BOOK);
        manager.start_init(Some(dir.path().to_path_buf()));
        manager.set_init_name("kit");
        manager.set_init_in_flight(true);
        assert!(manager.init_in_flight());
        let report = InitReport {
            root: dir.path().join("kit"),
            branch: Some("main".to_owned()),
            gitignore: None,
        };
        assert!(manager.finish_init(Ok(&report), 500));
        assert_eq!(manager.pending(), None);
        assert!(!manager.init_in_flight(), "nothing is in flight any more");
        let entry = manager.book().get(&report.root).unwrap();
        assert_eq!(entry.open_count(), 1);
        assert_eq!(entry.last_opened_at(), Some(500));
        assert_eq!(entry.added_at(), Some(500));
        assert_eq!(manager.selected_path(), Some(report.root.as_path()));
        assert_eq!(manager.entries_count(), 1);
        // The book on disk has it.
        let saved = std::fs::read_to_string(book_dir.path().join("repositories.json")).unwrap();
        assert!(saved.contains("kit"), "{saved}");
    }

    #[test]
    fn a_refused_init_keeps_the_dialog_open_with_what_git_said() {
        let mut manager = unsaved();
        manager.start_init(Some(PathBuf::from("/Users/me/src")));
        manager.set_init_name("kit");
        let error = InitError::NotEmpty(PathBuf::from("/Users/me/src/kit"));
        assert!(!manager.finish_init(Err(&error), 500));
        assert_eq!(
            manager.pending(),
            Some(&Pending::Init(Box::new(InitDraft {
                parent: Some(PathBuf::from("/Users/me/src")),
                name: "kit".to_owned(),
                branch: String::new(),
                template: 0,
                error: Some(error.to_string()),
            })))
        );
        assert!(!manager.init_in_flight());
        // Nothing was added, and nothing was created on disk.
        assert_eq!(manager.entries_count(), 0);
        // Typing again clears the error, so the dialog stops showing it.
        manager.set_init_name("kit2");
        assert_eq!(init_draft(&manager).error, None);
        assert_eq!(init_draft(&manager).name, "kit2");
        // With no dialog open there is nothing to finish.
        manager.cancel_pending();
        let report = InitReport {
            root: PathBuf::from("/Users/me/src/kit"),
            branch: None,
            gitignore: None,
        };
        assert!(!manager.finish_init(Ok(&report), 600));
        assert_eq!(manager.entries_count(), 0);
    }

    #[test]
    fn confirming_an_init_dialog_does_nothing_to_it() {
        let mut manager = unsaved();
        manager.start_init(None);
        assert!(!manager.confirm_pending());
        assert!(matches!(manager.pending(), Some(Pending::Init(_))));
        // Cancelling it also clears a flight that never ended.
        manager.set_init_in_flight(true);
        manager.cancel_pending();
        assert_eq!(manager.pending(), None);
        assert!(!manager.init_in_flight());
    }

    #[test]
    fn a_book_that_loaded_clean_or_was_missing_has_nothing_to_say() {
        let (manager, _dir) = from_json(EMPTY_BOOK);
        assert_eq!(manager.notice(), None);
        // A missing file is not news either: the first save creates it.
        let dir = tempfile::tempdir().unwrap();
        let manager = Manager::new(crate::config::load_from(
            &dir.path().join("pitui").join("repositories.json"),
        ));
        assert_eq!(manager.notice(), None);
        assert!(manager.writable());
        assert!(manager.rows().is_empty());
    }

    #[test]
    fn a_corrupt_book_is_reported_with_where_its_bytes_went() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(&path, "not a book at all").unwrap();
        let mut manager = Manager::new(crate::config::load_from(&path));
        assert_eq!(
            manager.notice(),
            Some(&Notice::Corrupt {
                kept: Some(dir.path().join("repositories.json.corrupt")),
            })
        );
        manager.dismiss_notice();
        assert_eq!(manager.notice(), None);
        // The book is empty, usable and writable: a corrupt file cost its own
        // content and nothing else.
        assert!(manager.writable());
        manager.open_path(PathBuf::from("/src/one"), 1);
        assert_eq!(manager.entries_count(), 1);
        assert_eq!(manager.save_failure(), None);
    }

    #[test]
    fn a_book_from_a_newer_app_is_reported_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let original: &str = r#"{"schema_version": 2, "repositories": [{"path": "/repo"}]}"#;
        std::fs::write(&path, original).unwrap();
        let mut manager = Manager::new(crate::config::load_from(&path));
        assert_eq!(
            manager.notice(),
            Some(&Notice::TooNew {
                found: 2,
                supported: crate::config::SCHEMA_VERSION,
            })
        );
        // Nothing of it was read, and nothing is written over it.
        assert!(!manager.writable());
        assert!(manager.rows().is_empty());
        manager.open_path(PathBuf::from("/src/one"), 1);
        assert_eq!(manager.save_failure(), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn a_book_with_no_data_directory_says_it_is_read_only() {
        // The book `config::open` hands over for this status is read-only and has
        // no file; only its notice is this module's to derive.
        let manager = Manager::new(LoadOutcome {
            book: Book::default(),
            status: LoadStatus::NoDataDir,
            path: None,
        });
        assert_eq!(manager.notice(), Some(&Notice::ReadOnly));
        assert_eq!(manager.book().path(), None);
        assert!(manager.rows().is_empty());
    }

    #[test]
    fn a_repaired_book_is_reported_only_when_something_was_dropped() {
        let outcome = |status| LoadOutcome {
            book: Book::default(),
            status,
            path: None,
        };
        assert_eq!(
            Manager::new(outcome(LoadStatus::Repaired { skipped: 0 })).notice(),
            None
        );
        assert_eq!(Manager::new(outcome(LoadStatus::Loaded)).notice(), None);
        assert_eq!(
            Manager::new(outcome(LoadStatus::Repaired { skipped: 3 })).notice(),
            Some(&Notice::Repaired { skipped: 3 })
        );
        // A file with a duplicate path in it is repaired by one entry.
        let (manager, _dir) = from_json(
            r#"{"schema_version": 1, "repositories": [{"path": "/repo"}, {"path": "/repo"}]}"#,
        );
        assert_eq!(manager.notice(), Some(&Notice::Repaired { skipped: 1 }));
        assert_eq!(manager.entries_count(), 1);
    }

    #[test]
    fn a_scan_lands_with_its_generation_and_lists_what_it_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("src");
        std::fs::create_dir(&root).unwrap();
        let mut manager = unsaved();
        manager.open_path(PathBuf::from("/src/one"), 1);
        let generation = manager.start_scan(root.clone());
        assert_eq!(generation, 1);
        assert_eq!(
            import(&manager),
            &ImportDraft {
                title: format!("Scan {}", display_path(&root)),
                items: Vec::new(),
                truncated: false,
                scanning: true,
                error: None,
                generation,
            }
        );
        // While it scans, importing adds nothing and leaves the dialog open.
        assert_eq!(manager.import_checked(2), 0);
        assert!(import(&manager).scanning);

        let alpha = root.join("alpha");
        assert!(manager.apply_scan(
            generation,
            Ok(ScanOutcome {
                hits: vec![
                    ScanHit {
                        path: alpha.clone(),
                        kind: ScanHitKind::Worktree,
                    },
                    ScanHit {
                        path: PathBuf::from("/src/one"),
                        kind: ScanHitKind::Bare,
                    },
                ],
                truncated: true,
                skipped: 0,
            })
        ));
        let draft = import(&manager);
        assert!(!draft.scanning);
        assert!(draft.truncated);
        assert_eq!(draft.error, None);
        // A repository the book already holds is a duplicate, and never checked.
        assert_eq!(
            draft.items,
            vec![
                ImportItem {
                    path: alpha,
                    verdict: ImportVerdict::New,
                    checked: true,
                },
                ImportItem {
                    path: PathBuf::from("/src/one"),
                    verdict: ImportVerdict::Duplicate,
                    checked: false,
                },
            ]
        );
    }

    #[test]
    fn an_outcome_from_a_cancelled_or_replaced_scan_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("src");
        std::fs::create_dir(&root).unwrap();
        let mut manager = unsaved();
        let alpha = root.join("alpha");
        let beta = root.join("beta");

        // The dialog was closed while the walk ran.
        let generation = manager.start_scan(root.clone());
        manager.cancel_pending();
        assert!(!manager.apply_scan(
            generation,
            Ok(outcome_of(std::slice::from_ref(&alpha), false))
        ));
        assert_eq!(manager.pending(), None);

        // A newer scan replaced it.
        let first = manager.start_scan(root.clone());
        let second = manager.start_scan(root.clone());
        assert_eq!(first + 1, second);
        assert!(!manager.apply_scan(first, Ok(outcome_of(std::slice::from_ref(&alpha), false))));
        assert!(import(&manager).items.is_empty());
        assert!(import(&manager).scanning);
        assert!(manager.apply_scan(second, Ok(outcome_of(std::slice::from_ref(&beta), false))));
        assert_eq!(
            import(&manager).items,
            vec![ImportItem {
                path: beta,
                verdict: ImportVerdict::New,
                checked: true,
            }]
        );
        // An outcome that arrives after the scan is over changes nothing.
        assert!(!manager.apply_scan(second, Ok(outcome_of(std::slice::from_ref(&alpha), false))));
        assert_eq!(import(&manager).items.len(), 1);
    }

    #[test]
    fn a_scan_that_could_not_run_says_why() {
        let mut manager = unsaved();
        let root = PathBuf::from("/nope");
        let generation = manager.start_scan(root.clone());
        assert!(manager.apply_scan(generation, Err(ScanError::NotADirectory(root))));
        let draft = import(&manager);
        assert_eq!(
            draft.error.as_deref(),
            Some("/nope is not a directory; nothing was scanned")
        );
        assert!(!draft.scanning);
        assert!(draft.items.is_empty());
    }

    #[test]
    fn picked_folders_are_new_duplicates_or_invalid() {
        let mut manager = unsaved();
        manager.open_path(PathBuf::from("/src/one"), 1);
        manager.start_add(vec![
            (PathBuf::from("/src/one"), Ok(())),
            (PathBuf::from("/src/fresh"), Ok(())),
            (
                PathBuf::from("/src/not"),
                Err("not a git repository".to_owned()),
            ),
        ]);
        assert_eq!(import(&manager).title, "Add repositories");
        assert!(!import(&manager).scanning);
        assert_eq!(
            verdicts(&manager),
            [
                ImportVerdict::Duplicate,
                ImportVerdict::New,
                ImportVerdict::Invalid {
                    reason: "not a git repository".to_owned(),
                },
            ]
        );
        // Only what can be added is checked.
        assert_eq!(checked(&manager), [false, true, false]);
    }

    #[test]
    fn only_a_new_item_can_be_checked() {
        let mut manager = unsaved();
        manager.start_add(vec![
            (PathBuf::from("/src/fresh"), Ok(())),
            (
                PathBuf::from("/src/not"),
                Err("not a git repository".to_owned()),
            ),
        ]);
        // Checking and unchecking the item that can be added.
        manager.toggle_item(0);
        assert_eq!(checked(&manager), [false, false]);
        manager.toggle_item(0);
        assert_eq!(checked(&manager), [true, false]);
        // An invalid item cannot be checked, and an index past the end is no item.
        manager.toggle_item(1);
        manager.toggle_item(99);
        assert_eq!(checked(&manager), [true, false]);
        manager.check_all();
        assert_eq!(checked(&manager), [true, false]);
        manager.uncheck_all();
        assert_eq!(checked(&manager), [false, false]);
    }

    #[test]
    fn importing_adds_the_checked_items_only_and_saves_them() {
        let (mut manager, dir) = from_json(EMPTY_BOOK);
        let one = PathBuf::from("/src/one");
        let two = PathBuf::from("/src/two");
        manager.start_add(vec![(one.clone(), Ok(())), (two.clone(), Ok(()))]);
        manager.toggle_item(1);
        assert_eq!(checked(&manager), [true, false]);
        assert_eq!(manager.import_checked(700), 1);
        assert_eq!(manager.pending(), None);
        let entry = manager.book().get(&one).unwrap();
        assert_eq!(entry.added_at(), Some(700));
        assert_eq!(entry.open_count(), 0, "importing is not opening");
        assert_eq!(entry.last_opened_at(), None);
        assert_eq!(manager.book().get(&two), None);
        // The book on disk has what was added.
        let saved = std::fs::read_to_string(dir.path().join("repositories.json")).unwrap();
        assert!(saved.contains("/src/one"), "{saved}");
        assert!(!saved.contains("/src/two"), "{saved}");

        // Importing the same paths again offers one duplicate less to add.
        manager.start_add(vec![
            (one.clone(), Ok(())),
            (two.clone(), Ok(())),
            (PathBuf::from("/src/three"), Ok(())),
        ]);
        assert_eq!(
            verdicts(&manager),
            [
                ImportVerdict::Duplicate,
                ImportVerdict::New,
                ImportVerdict::New
            ]
        );
        assert_eq!(manager.import_checked(800), 2);
        assert_eq!(manager.entries_count(), 3);

        // A third time everything is a duplicate, and nothing is added.
        manager.start_add(vec![
            (one.clone(), Ok(())),
            (two.clone(), Ok(())),
            (PathBuf::from("/src/three"), Ok(())),
        ]);
        assert_eq!(
            verdicts(&manager),
            [
                ImportVerdict::Duplicate,
                ImportVerdict::Duplicate,
                ImportVerdict::Duplicate
            ]
        );
        manager.check_all();
        assert_eq!(checked(&manager), [false, false, false]);
        assert_eq!(manager.import_checked(900), 0);
        assert_eq!(manager.pending(), None);
        assert_eq!(manager.entries_count(), 3);
    }

    #[test]
    fn importing_keeps_the_recent_section_in_its_own_order() {
        let mut manager = unsaved();
        manager.open_path(PathBuf::from("/src/opened"), 1);
        manager.start_add(vec![(PathBuf::from("/src/found"), Ok(()))]);
        assert_eq!(manager.import_checked(2), 1);
        let recent: Vec<&Path> = manager
            .rows()
            .iter()
            .filter(|row| matches!(row, Row::Recent { .. }))
            .filter_map(Row::path)
            .collect();
        assert_eq!(recent, [Path::new("/src/opened"), Path::new("/src/found")]);
        // The imported repository is on the list all the same.
        assert_eq!(
            label(&manager, "/src/found"),
            ("found".to_owned(), "/src".to_owned())
        );
        assert_eq!(manager.entries_count(), 2);
    }

    #[test]
    fn cancelling_an_import_adds_nothing() {
        let (mut manager, _dir) = from_json(EMPTY_BOOK);
        manager.start_add(vec![(PathBuf::from("/src/one"), Ok(()))]);
        manager.cancel_pending();
        assert_eq!(manager.pending(), None);
        assert_eq!(manager.entries_count(), 0);
        // With no dialog open, importing adds nothing either.
        assert_eq!(manager.import_checked(1), 0);
        // Confirming an import dialog is not importing: the dialog has its own
        // button for that.
        manager.start_add(vec![(PathBuf::from("/src/one"), Ok(()))]);
        assert!(!manager.confirm_pending());
        assert!(matches!(manager.pending(), Some(Pending::Import(_))));
        assert_eq!(manager.entries_count(), 0);
    }

    #[test]
    fn the_clone_dialog_starts_empty_over_the_clone_directory() {
        let mut manager = unsaved();
        manager.start_clone(Some(PathBuf::from("/Users/me/src")));
        let draft = CloneDraft::new(Some(PathBuf::from("/Users/me/src")));
        assert_eq!(manager.clone_draft(), Some(&draft));
        assert_eq!(manager.clone_target(), None);
        assert_eq!(manager.clone_request().unwrap_err(), "Enter a URL");
        assert_eq!(manager.clone_test_request(), None);
        // With no dialog open there is no request either.
        manager.cancel_pending();
        assert_eq!(manager.clone_draft(), None);
        assert_eq!(
            manager.clone_request().unwrap_err(),
            "There is no clone to run."
        );
    }

    #[test]
    fn the_clone_target_follows_the_url_until_a_name_is_typed() {
        let mut manager = unsaved();
        manager.start_clone(Some(PathBuf::from("/Users/me/src")));
        manager.set_clone_url(" https://github.com/acme/pitui.git ");
        assert_eq!(
            manager.clone_request().unwrap(),
            (
                "https://github.com/acme/pitui.git".to_owned(),
                PathBuf::from("/Users/me/src/pitui")
            )
        );
        assert_eq!(
            manager.clone_target(),
            Some(PathBuf::from("/Users/me/src/pitui"))
        );
        // A typed name wins, and a URL change no longer re-derives it.
        manager.set_clone_name("  fork  ");
        manager.set_clone_url("https://github.com/acme/other.git");
        assert_eq!(
            manager.clone_request().unwrap().1,
            PathBuf::from("/Users/me/src/fork")
        );
        // A name with a separator, or a blank one the URL cannot derive from.
        manager.set_clone_name("a/b");
        assert_eq!(
            manager.clone_request().unwrap_err(),
            "Use a plain folder name"
        );
        manager.set_clone_name("");
        manager.set_clone_url("https://github.com/");
        assert_eq!(manager.clone_request().unwrap_err(), "Enter a name");
        // No folder: nothing to preview and nothing to ask for.
        manager.set_clone_url("https://github.com/acme/pitui.git");
        manager.set_clone_parent(None);
        assert_eq!(manager.clone_target(), None);
        assert_eq!(manager.clone_request().unwrap_err(), "Choose a directory");
    }

    #[test]
    fn the_clone_sees_what_the_test_said_in_place() {
        let mut manager = unsaved();
        manager.start_clone(Some(PathBuf::from("/Users/me/src")));
        // Nothing to ask: there is no URL.
        assert_eq!(manager.clone_test_request(), None);
        manager.set_clone_url("https://github.com/acme/pitui.git");
        assert_eq!(
            manager.clone_test_request(),
            Some("https://github.com/acme/pitui.git".to_owned())
        );
        let connected = Ok(TestSummary {
            head: Some("1a2b3c4d5e6f".to_owned()),
            refs: 12,
        });
        manager.finish_clone_test(connected.clone());
        assert_eq!(
            manager.clone_draft().map(|draft| draft.test.clone()),
            Some(Some(connected))
        );
        // A failed test is its own error line, and a URL change forgets both.
        manager.finish_clone_test(Err("Could not resolve host.".to_owned()));
        assert_eq!(
            manager.clone_draft().and_then(|draft| draft.error.clone()),
            Some("Could not resolve host.".to_owned())
        );
        manager.set_clone_url("https://github.com/acme/other.git");
        assert_eq!(
            manager.clone_draft().and_then(|draft| draft.test.clone()),
            None
        );
        assert_eq!(
            manager.clone_draft().and_then(|draft| draft.error.clone()),
            None
        );
        // The test does not gate the clone.
        assert!(manager.clone_request().is_ok());
    }

    #[test]
    fn a_clone_in_flight_is_not_asked_for_twice_and_its_end_closes_the_dialog() {
        let (mut manager, _dir) = from_json(EMPTY_BOOK);
        manager.start_clone(Some(PathBuf::from("/Users/me/src")));
        manager.set_clone_url("https://github.com/acme/pitui.git");
        assert!(manager.clone_request().is_ok());
        manager.set_clone_activity(Some(7));
        assert_eq!(manager.clone_activity(), Some(7));
        assert_eq!(
            manager.clone_draft().map(|draft| draft.phase),
            Some(ClonePhase::Cloning)
        );
        assert_eq!(
            manager.clone_request().unwrap_err(),
            "The clone is waiting for something else to finish."
        );
        assert_eq!(manager.clone_test_request(), None);
        manager.clone_progress(Some("Receiving objects 45%".to_owned()));
        assert_eq!(
            manager
                .clone_draft()
                .and_then(|draft| draft.progress.clone()),
            Some("Receiving objects 45%".to_owned())
        );
        // Escape now asks to stop, and asks only once.
        assert!(manager.request_clone_cancel());
        assert_eq!(
            manager.clone_draft().map(|draft| draft.phase),
            Some(ClonePhase::Cancelled)
        );
        assert!(!manager.request_clone_cancel());
        // Closing the dialog is not the app's business: the activity is kept
        // until the app says how the clone ended.
        manager.cancel_pending();
        assert_eq!(manager.clone_activity(), Some(7));
        manager.clone_ended(Err("The remote hung up.".to_owned()));
        assert_eq!(manager.clone_activity(), None);
        assert_eq!(manager.pending(), None);
    }

    #[test]
    fn a_clone_that_lands_is_in_the_book_and_selected_and_the_dialog_closes() {
        let (mut manager, dir) = from_json(EMPTY_BOOK);
        manager.start_clone(Some(PathBuf::from("/Users/me/src")));
        manager.set_clone_url("https://github.com/acme/pitui.git");
        manager.set_clone_activity(Some(7));
        manager.clone_landed(Path::new("/Users/me/src/pitui"), 500);
        assert_eq!(manager.clone_activity(), None);
        assert_eq!(manager.pending(), None);
        assert_eq!(
            manager.selected_path(),
            Some(Path::new("/Users/me/src/pitui"))
        );
        assert_eq!(manager.entries_count(), 1);
        // The book on disk knows it too.
        let path = dir.path().join("repositories.json");
        let book = crate::config::load_from(&path);
        assert!(book.book.get(Path::new("/Users/me/src/pitui")).is_some());
    }

    #[test]
    fn a_clone_that_fails_keeps_the_form_with_gits_words() {
        let mut manager = unsaved();
        manager.start_clone(Some(PathBuf::from("/Users/me/src")));
        manager.set_clone_url("https://github.com/acme/pitui.git");
        manager.set_clone_name("pitui");
        manager.set_clone_activity(Some(7));
        manager.clone_ended(Err("Repository not found.".to_owned()));
        assert_eq!(manager.clone_activity(), None);
        let draft = manager.clone_draft().expect("the dialog stays");
        assert_eq!(draft.phase, ClonePhase::Idle);
        assert_eq!(draft.error.as_deref(), Some("Repository not found."));
        // What was typed is still there, and the clone can be asked for again.
        assert_eq!(draft.url, "https://github.com/acme/pitui.git");
        assert_eq!(draft.name, "pitui");
        assert!(manager.clone_request().is_ok());
        // An end without a dialog is nothing to show.
        manager.cancel_pending();
        manager.clone_ended(Err("Late answer.".to_owned()));
        assert_eq!(manager.pending(), None);
    }

    #[test]
    fn now_reads_the_clock_in_seconds() {
        let before = now();
        assert!(before > 1_700_000_000, "{before}");
        assert!(now() >= before);
    }
}
