//! UI-free state for the desktop client.
//!
//! Everything in this module is plain data so the rules that matter — stale
//! response guards, selection, change grouping, date and failure formatting —
//! stay testable without a GPUI context.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pitui_core::{
    Branch, CommitHash, Frontier, GraphRow, Tag, WorkingTreeChange, visible_position, visible_rows,
};
use pitui_git::GitFailure;
use pitui_git::desktop::{Details, HistoryPage, HistoryRow, Snapshot};

use crate::ref_tree::RefTree;

/// Rows fetched per history request.
pub const HISTORY_PAGE: usize = 200;
/// Longest Git failure message shown in a banner.
pub const MAX_FAILURE_CHARS: usize = 240;

const SECONDS_PER_DAY: i64 = 86_400;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    #[default]
    History,
    Changes,
}

/// Identifies one snapshot request. Responses carrying an older generation are
/// dropped, so rapid refreshes and repository switches cannot resurrect stale
/// data or let a slow repository overwrite a faster one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation(u64);

/// The load a refresh or a switch starts, for the caller to run against Git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadRequest {
    pub generation: Generation,
    /// Directory to run in.
    pub target: PathBuf,
    /// Starting points the history is walked from; `None` walks every ref.
    pub scope: Option<Vec<String>>,
    pub first_parent: bool,
    /// Rows to fetch at once: a refresh keeps what the user already paged in.
    pub limit: usize,
}

/// Identifies one page request of the history chain on screen. The chain is
/// anchored on the starting points the first page recorded, so pages keep
/// their order however refs move while they stream in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageRequest {
    pub generation: Generation,
    pub tips: Vec<String>,
    pub first_parent: bool,
    /// Rows the chain already delivered; the page starts after them.
    pub skip: usize,
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailsRequest {
    pub generation: Generation,
    pub oid: CommitHash,
    /// Counts every details request, so a response to an earlier request for
    /// the very same commit is still recognised as stale.
    pub sequence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The response belonged to a superseded request.
    Stale,
    /// `replaced` is set when a different repository (or the first one) landed.
    Applied {
        replaced: bool,
    },
    Failed,
}

#[derive(Clone, Debug)]
pub struct Session {
    generation: Generation,
    /// Directory the next load runs in.
    target: PathBuf,
    loaded: Option<Snapshot>,
    loading: bool,
    failure: Option<String>,
    /// Starting points the history is walked from; `None` walks every ref.
    scope: Option<Vec<String>>,
    first_parent: bool,
    /// Starting points of the chain on screen, as its first page recorded them.
    tips: Vec<String>,
    /// The same starting points as commit ids, for the folding pass.
    tip_oids: Vec<CommitHash>,
    page_request: Option<PageRequest>,
    pub pane: Pane,
    selected: Option<usize>,
    /// Merges whose side lines are folded away.
    collapsed: HashSet<CommitHash>,
    /// The row folding hid, brought back when that merge expands again.
    fold_anchor: Option<CommitHash>,
    /// Indices into the history that are on screen, ascending.
    visible: Vec<usize>,
    details: Option<Details>,
    details_oid: Option<CommitHash>,
    details_request: Option<DetailsRequest>,
    details_sequence: u64,
    details_failure: Option<String>,
    notice: Option<String>,
    copied: bool,
    /// Lanes still open below the last row; pages continue from here.
    frontier: Frontier,
    /// Lane layout of the loaded history, one entry per row.
    graph: Vec<GraphRow>,
    /// Sidebar ref tree: pinning, grouping and narrowing of this repository.
    ref_tree: RefTree,
}

impl Session {
    pub fn initial(target: PathBuf) -> Self {
        Self {
            generation: Generation(0),
            target,
            loaded: None,
            loading: false,
            failure: None,
            scope: None,
            first_parent: false,
            tips: Vec::new(),
            tip_oids: Vec::new(),
            page_request: None,
            pane: Pane::History,
            selected: None,
            collapsed: HashSet::new(),
            fold_anchor: None,
            visible: Vec::new(),
            details: None,
            details_oid: None,
            details_request: None,
            details_sequence: 0,
            details_failure: None,
            notice: None,
            copied: false,
            frontier: Frontier::new(),
            graph: Vec::new(),
            ref_tree: RefTree::default(),
        }
    }

    /// Invalidates every response in flight and describes the next load. A
    /// refresh of the repository on screen keeps its data and selection; any
    /// other target drops them at once, so the old repository never shows while
    /// the new one loads and a failed switch still has `target` to retry against.
    pub fn begin_load(&mut self, target: PathBuf) -> LoadRequest {
        if self
            .loaded
            .as_ref()
            .is_none_or(|snapshot| snapshot.root != target)
        {
            self.clear_repository();
            self.scope = None;
            self.collapsed.clear();
            self.fold_anchor = None;
            self.ref_tree = RefTree::default();
        }
        self.generation.0 += 1;
        self.target = target.clone();
        self.loading = true;
        self.notice = None;
        self.copied = false;
        self.details_request = None;
        self.page_request = None;
        LoadRequest {
            generation: self.generation,
            target,
            scope: self.scope.clone(),
            first_parent: self.first_parent,
            limit: self.history().len().max(HISTORY_PAGE),
        }
    }

    fn clear_repository(&mut self) {
        self.loaded = None;
        self.graph.clear();
        self.frontier = Frontier::new();
        self.tips.clear();
        self.tip_oids.clear();
        self.visible.clear();
        self.selected = None;
        self.clear_details();
    }

    /// Applies a snapshot response. `Err` keeps the previous data when it
    /// belongs to the repository that just failed, and drops it otherwise so a
    /// failed switch can never show another repository's commits.
    pub fn apply_snapshot(
        &mut self,
        generation: Generation,
        outcome: Result<Snapshot, GitFailure>,
    ) -> Outcome {
        if generation != self.generation {
            return Outcome::Stale;
        }
        self.loading = false;
        match outcome {
            Ok(snapshot) => {
                let replaced = self
                    .loaded
                    .as_ref()
                    .is_none_or(|previous| previous.root != snapshot.root);
                // Only a refresh of the repository on screen carries the
                // selection over; a switch starts at the newest commit.
                let previous_oid = if replaced {
                    None
                } else {
                    self.selected_oid().cloned()
                };
                self.frontier = Frontier::new();
                self.graph = self.frontier.extend(
                    snapshot
                        .history
                        .iter()
                        .map(|row| (&row.oid, row.parents.as_slice())),
                );
                self.tips = snapshot.tips.clone();
                self.tip_oids = tip_oids(&snapshot);
                self.page_request = None;
                self.loaded = Some(snapshot);
                self.failure = None;
                self.clear_details();
                self.selected = if self.history().is_empty() {
                    None
                } else {
                    Some(
                        previous_oid
                            .and_then(|oid| self.find_commit(&oid))
                            .unwrap_or(0),
                    )
                };
                self.refold();
                self.keep_selection_visible();
                Outcome::Applied { replaced }
            }
            Err(failure) => {
                // `begin_load` already dropped every other repository's data,
                // so whatever is left belongs to the target that just failed.
                self.failure = Some(sanitize_failure(&failure.stderr));
                Outcome::Failed
            }
        }
    }

    /// Describes the next page of the chain, unless none is worth asking for.
    pub fn begin_page(&mut self) -> Option<PageRequest> {
        if !self.has_more() || self.loading || self.page_request.is_some() {
            return None;
        }
        let request = PageRequest {
            generation: self.generation,
            tips: self.tips.clone(),
            first_parent: self.first_parent,
            skip: self.history().len(),
            limit: HISTORY_PAGE,
        };
        self.page_request = Some(request.clone());
        Some(request)
    }

    /// Appends a page to the chain. Rows the chain already holds are dropped:
    /// they can only appear when refs moved under a chain that was not
    /// refreshed, and the notice says so instead of showing a commit twice.
    pub fn apply_page(
        &mut self,
        request: &PageRequest,
        outcome: Result<HistoryPage, GitFailure>,
    ) -> Outcome {
        if self.page_request.as_ref() != Some(request) || request.generation != self.generation {
            return Outcome::Stale;
        }
        self.page_request = None;
        let Some(loaded) = self.loaded.as_ref() else {
            return Outcome::Stale;
        };
        match outcome {
            Ok(page) => {
                let known: HashSet<&CommitHash> =
                    loaded.history.iter().map(|row| &row.oid).collect();
                let mut shifted = false;
                let fresh: Vec<HistoryRow> = page
                    .rows
                    .into_iter()
                    .filter(|row| {
                        shifted |= known.contains(&row.oid);
                        !known.contains(&row.oid)
                    })
                    .collect();
                self.graph.extend(
                    self.frontier
                        .extend(fresh.iter().map(|row| (&row.oid, row.parents.as_slice()))),
                );
                let loaded = self.loaded.as_mut().expect("checked above");
                loaded.history.extend(fresh);
                loaded.has_more = page.has_more;
                if shifted {
                    self.notice = Some(
                        "Refs moved while more history was loading; refresh to reload the list."
                            .to_string(),
                    );
                }
                self.refold();
                Outcome::Applied { replaced: false }
            }
            Err(failure) => {
                self.notice = Some(format!(
                    "Could not load more history: {}",
                    sanitize_failure(&failure.stderr)
                ));
                Outcome::Failed
            }
        }
    }

    pub fn is_paging(&self) -> bool {
        self.page_request.is_some()
    }

    pub fn ref_tree(&self) -> &RefTree {
        &self.ref_tree
    }

    pub fn ref_tree_mut(&mut self) -> &mut RefTree {
        &mut self.ref_tree
    }

    /// Starting points the history is walked from; `None` walks every ref.
    pub fn scope(&self) -> Option<&[String]> {
        self.scope.as_deref()
    }

    /// Limits the history to `scope` starting points (`None` is every ref).
    /// The caller reloads; reports whether the scope changed.
    pub fn set_scope(&mut self, scope: Option<Vec<String>>) -> bool {
        if self.scope == scope {
            return false;
        }
        self.scope = scope;
        true
    }

    pub fn first_parent(&self) -> bool {
        self.first_parent
    }

    /// Switches between the full graph and first-parent chains; the caller
    /// reloads. Folding is untouched: the two never mix.
    pub fn toggle_first_parent(&mut self) -> bool {
        self.first_parent = !self.first_parent;
        true
    }

    pub fn load_target(&self) -> &Path {
        match &self.loaded {
            Some(snapshot) => &snapshot.root,
            None => &self.target,
        }
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.loaded.as_ref()
    }

    pub fn root(&self) -> Option<&Path> {
        self.loaded.as_ref().map(|snapshot| snapshot.root.as_path())
    }

    pub fn history(&self) -> &[HistoryRow] {
        self.loaded
            .as_ref()
            .map_or(&[], |snapshot| &snapshot.history)
    }

    pub fn branches(&self) -> &[Branch] {
        self.loaded
            .as_ref()
            .map_or(&[], |snapshot| &snapshot.branches)
    }

    pub fn tags(&self) -> &[Tag] {
        self.loaded.as_ref().map_or(&[], |snapshot| &snapshot.tags)
    }

    /// Lane layout of [`Self::history`], one entry per row.
    pub fn graph(&self) -> &[GraphRow] {
        &self.graph
    }

    /// Columns the history gutter must reserve for the loaded history.
    pub fn lane_count(&self) -> usize {
        self.graph
            .iter()
            .map(|row| row.lanes_above.max(row.lanes_below).max(row.lane + 1))
            .max()
            .unwrap_or(0)
    }

    /// History rows on screen, as indices into [`Self::history`], ascending.
    pub fn visible(&self) -> &[usize] {
        &self.visible
    }

    /// Position of history row `index` on screen; `None` while folded away.
    pub fn visible_position(&self, index: usize) -> Option<usize> {
        visible_position(&self.visible, index)
    }

    pub fn hidden_count(&self) -> usize {
        self.history().len() - self.visible.len()
    }

    pub fn is_merge(&self, index: usize) -> bool {
        self.history()
            .get(index)
            .is_some_and(|row| row.parents.len() > 1)
    }

    pub fn is_collapsed(&self, index: usize) -> bool {
        self.history()
            .get(index)
            .is_some_and(|row| self.collapsed.contains(&row.oid))
    }

    /// Recomputes which rows the folded merges leave on screen.
    fn refold(&mut self) {
        self.visible = visible_rows(
            self.history()
                .iter()
                .map(|row| (&row.oid, row.parents.as_slice())),
            &self.tip_oids,
            &self.collapsed,
        );
    }

    /// A row folded away hands the selection to the nearest row above it.
    fn keep_selection_visible(&mut self) {
        let Some(selected) = self.selected else {
            return;
        };
        if self.visible_position(selected).is_some() {
            return;
        }
        let stand_in = self
            .visible
            .iter()
            .rev()
            .find(|index| **index < selected)
            .or_else(|| self.visible.first())
            .copied();
        if let Some(index) = stand_in {
            self.select(Some(index));
        } else {
            self.selected = None;
            self.clear_details();
        }
    }

    /// Collapses or expands the selected merge. Returns whether the graph
    /// changed; a commit with one parent is never folded.
    pub fn toggle_fold(&mut self) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        if self.collapsed.contains(&self.history()[index].oid) {
            self.expand(index)
        } else {
            self.collapse(index)
        }
    }

    pub fn collapse(&mut self, index: usize) -> bool {
        let Some(row) = self.history().get(index) else {
            return false;
        };
        if row.parents.len() < 2 || !self.collapsed.insert(row.oid.clone()) {
            return false;
        }
        let selected = self.selected;
        self.refold();
        if let Some(selected) = selected
            && self.visible_position(selected).is_none()
        {
            self.fold_anchor = Some(self.history()[selected].oid.clone());
            self.select(Some(index));
        }
        true
    }

    pub fn expand(&mut self, index: usize) -> bool {
        let Some(oid) = self.history().get(index).map(|row| row.oid.clone()) else {
            return false;
        };
        if !self.collapsed.remove(&oid) {
            return false;
        }
        self.refold();
        if let Some(anchor) = self.fold_anchor.take()
            && let Some(index) = self.find_commit(&anchor)
            && self.visible_position(index).is_some()
        {
            self.select(Some(index));
        }
        true
    }

    pub fn fold_all(&mut self) -> bool {
        let merges: Vec<CommitHash> = self
            .history()
            .iter()
            .filter(|row| row.parents.len() > 1)
            .map(|row| row.oid.clone())
            .collect();
        if merges.iter().all(|oid| self.collapsed.contains(oid)) {
            return false;
        }
        let selected = self.selected;
        self.collapsed.extend(merges);
        self.refold();
        if let Some(selected) = selected
            && self.visible_position(selected).is_none()
        {
            self.fold_anchor = Some(self.history()[selected].oid.clone());
            self.keep_selection_visible();
        }
        true
    }

    pub fn unfold_all(&mut self) -> bool {
        if self.collapsed.is_empty() {
            return false;
        }
        self.collapsed.clear();
        self.refold();
        if let Some(anchor) = self.fold_anchor.take()
            && let Some(index) = self.find_commit(&anchor)
        {
            self.select(Some(index));
        }
        true
    }

    pub fn head_oid(&self) -> Option<&CommitHash> {
        self.loaded
            .as_ref()
            .and_then(|snapshot| snapshot.head.as_ref())
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// The branch has no commits yet.
    pub fn is_unborn(&self) -> bool {
        self.loaded.is_some() && self.head_oid().is_none()
    }

    /// `HEAD` points at a commit instead of a branch.
    pub fn is_detached(&self) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|snapshot| snapshot.branch.is_none() && snapshot.head.is_some())
    }

    pub fn working_tree_count(&self) -> usize {
        self.loaded
            .as_ref()
            .map_or(0, |snapshot| snapshot.changes.len())
    }

    pub fn has_more(&self) -> bool {
        self.loaded
            .as_ref()
            .is_some_and(|snapshot| snapshot.has_more)
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    pub fn selected_row(&self) -> Option<&HistoryRow> {
        self.selected.and_then(|index| self.history().get(index))
    }

    pub fn selected_oid(&self) -> Option<&CommitHash> {
        self.selected_row().map(|row| &row.oid)
    }

    /// On-screen position of the selection; `None` while nothing is selected
    /// or the selected row is folded away.
    pub fn selected_visible_position(&self) -> Option<usize> {
        self.selected.and_then(|index| self.visible_position(index))
    }

    pub fn find_commit(&self, oid: &CommitHash) -> Option<usize> {
        find_commit(self.history(), oid)
    }

    /// Returns whether the selection actually moved. Details belong to the
    /// selected commit, so both the ones on screen and the request in flight
    /// are dropped the moment it moves.
    pub fn select(&mut self, index: Option<usize>) -> bool {
        let len = self.history().len();
        let clamped = match (index, len) {
            (Some(index), len) if len > 0 => Some(index.min(len - 1)),
            _ => None,
        };
        if clamped == self.selected {
            return false;
        }
        self.selected = clamped;
        self.copied = false;
        self.clear_details();
        true
    }

    /// Selects the row at an on-screen position.
    pub fn select_visible(&mut self, position: usize) -> bool {
        let Some(&index) = self.visible.get(position) else {
            return false;
        };
        self.select(Some(index))
    }

    /// Moves the selection by on-screen rows, skipping folded ones.
    pub fn move_selection(&mut self, delta: isize) -> bool {
        let count = self.visible.len();
        if count == 0 {
            return false;
        }
        let Some(current) = self.selected_visible_position() else {
            return self.select_visible(0);
        };
        let next = (current as isize + delta).clamp(0, count as isize - 1);
        self.select_visible(next as usize)
    }

    pub fn details(&self) -> Option<&Details> {
        self.details.as_ref()
    }

    pub fn details_failure(&self) -> Option<&str> {
        self.details_failure.as_deref()
    }

    /// Details for `oid` are already on screen.
    pub fn details_current(&self, oid: &CommitHash) -> bool {
        self.details.is_some() && self.details_oid.as_ref() == Some(oid)
    }

    /// A request for `oid` is already in flight for the current generation.
    pub fn details_pending(&self, oid: &CommitHash) -> bool {
        self.details_request
            .as_ref()
            .is_some_and(|request| request.oid == *oid && request.generation == self.generation)
    }

    pub fn begin_details(&mut self, oid: CommitHash) -> DetailsRequest {
        self.details_sequence += 1;
        let request = DetailsRequest {
            generation: self.generation,
            oid,
            sequence: self.details_sequence,
        };
        self.details_request = Some(request.clone());
        self.details_failure = None;
        request
    }

    /// Returns whether the response was applied; responses to superseded
    /// requests and for a commit that is no longer selected are dropped.
    pub fn apply_details(
        &mut self,
        request: &DetailsRequest,
        outcome: Result<Details, GitFailure>,
    ) -> bool {
        if self.details_request.as_ref() != Some(request)
            || request.generation != self.generation
            || self.selected_oid() != Some(&request.oid)
        {
            return false;
        }
        self.details_request = None;
        match outcome {
            Ok(details) => {
                self.details = Some(details);
                self.details_oid = Some(request.oid.clone());
            }
            Err(failure) => {
                self.details = None;
                self.details_oid = None;
                self.details_failure = Some(sanitize_failure(&failure.stderr));
            }
        }
        true
    }

    pub fn clear_details(&mut self) {
        self.details = None;
        self.details_oid = None;
        self.details_failure = None;
        self.details_request = None;
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn set_notice(&mut self, notice: Option<String>) {
        self.notice = notice;
    }

    pub fn copied(&self) -> bool {
        self.copied
    }

    pub fn mark_copied(&mut self) {
        self.copied = true;
    }

    pub fn show_pane(&mut self, pane: Pane) {
        self.pane = pane;
    }

    /// Repository name for the toolbar, even before the first snapshot lands.
    pub fn repository_label(&self) -> String {
        repository_name(self.load_target())
    }

    pub fn path_label(&self) -> String {
        display_path(self.load_target())
    }
}

/// The commits the folding pass must keep on screen whatever is folded:
/// every ref tip of the snapshot.
fn tip_oids(snapshot: &Snapshot) -> Vec<CommitHash> {
    let mut oids: Vec<CommitHash> = snapshot
        .branches
        .iter()
        .map(|branch| &branch.head)
        .chain(snapshot.tags.iter().map(|tag| &tag.target))
        .chain(snapshot.head.as_ref())
        .cloned()
        .collect();
    oids.extend(
        snapshot
            .tips
            .iter()
            .filter(|tip| is_oid(tip))
            .cloned()
            .map(CommitHash),
    );
    oids.sort();
    oids.dedup();
    oids
}

fn is_oid(tip: &str) -> bool {
    matches!(tip.len(), 40 | 64) && tip.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn repository_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| display_path(root))
}

pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Redacts URL-like tokens, drops control characters and collapses Git stderr
/// into one bounded line. Command arguments are never part of the message.
pub fn sanitize_failure(stderr: &str) -> String {
    let redacted = pitui_git::sanitize_log_text(stderr, MAX_FAILURE_CHARS);
    let mut message = String::with_capacity(redacted.len());
    let mut pending_space = false;
    for character in redacted.chars() {
        if character.is_control() {
            if character == '\n' || character == '\r' || character == '\t' {
                pending_space = !message.is_empty();
            }
            continue;
        }
        if character == ' ' {
            pending_space = !message.is_empty();
            continue;
        }
        if pending_space {
            message.push(' ');
            pending_space = false;
        }
        message.push(character);
    }
    if message.is_empty() {
        "Git reported no error details".to_string()
    } else {
        message
    }
}

/// Splits `git log --decorate` output into labels, dropping the `HEAD -> ` prefix.
pub fn ref_labels(decorations: &str) -> Vec<String> {
    decorations
        .split(',')
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
        .map(|label| label.strip_prefix("HEAD -> ").unwrap_or(label).to_string())
        .collect()
}

pub fn find_commit(history: &[HistoryRow], oid: &CommitHash) -> Option<usize> {
    history.iter().position(|row| &row.oid == oid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeGroup {
    Conflicted,
    Staged,
    Unstaged,
    Untracked,
}

impl ChangeGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Conflicted => "Conflicted",
            Self::Staged => "Staged",
            Self::Unstaged => "Unstaged",
            Self::Untracked => "Untracked",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeEntry {
    pub status: String,
    pub path: String,
    pub old_path: Option<String>,
}

impl ChangeEntry {
    fn new(change: &WorkingTreeChange) -> Self {
        Self {
            status: change.status_code(),
            path: change.path.as_str().to_string(),
            old_path: change
                .old_path
                .as_ref()
                .map(|path| path.as_str().to_string()),
        }
    }
}

/// Groups porcelain entries into the four sections the changes pane shows, in
/// display order and without empty sections. A path modified in both the index
/// and the worktree appears under both.
pub fn group_changes(changes: &[WorkingTreeChange]) -> Vec<(ChangeGroup, Vec<ChangeEntry>)> {
    [
        ChangeGroup::Conflicted,
        ChangeGroup::Staged,
        ChangeGroup::Unstaged,
        ChangeGroup::Untracked,
    ]
    .into_iter()
    .filter_map(|group| {
        let entries = changes
            .iter()
            .filter(|change| belongs_to(change, group))
            .map(ChangeEntry::new)
            .collect::<Vec<_>>();
        (!entries.is_empty()).then_some((group, entries))
    })
    .collect()
}

fn belongs_to(change: &WorkingTreeChange, group: ChangeGroup) -> bool {
    match group {
        ChangeGroup::Conflicted => change.is_conflicted(),
        ChangeGroup::Staged => !change.is_conflicted() && change.has_staged_changes(),
        ChangeGroup::Unstaged => {
            !change.is_conflicted() && !change.is_untracked() && change.has_worktree_changes()
        }
        ChangeGroup::Untracked => change.is_untracked(),
    }
}

/// Formats a strict ISO 8601 Git date for a history column. Both the commit and
/// "now" are read in the commit's own offset, so the label matches what Git
/// prints instead of drifting with the machine timezone.
pub fn format_date(iso: &str, now: SystemTime) -> String {
    let Some((instant, offset)) = parse_instant(iso) else {
        return iso.to_string();
    };
    let local = instant + offset;
    let commit_day = local.div_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(commit_day);
    let seconds = local.rem_euclid(SECONDS_PER_DAY);
    let now_secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
        + offset;
    let now_day = now_secs.div_euclid(SECONDS_PER_DAY);
    let clock = format!("{:02}:{:02}", seconds / 3600, (seconds % 3600) / 60);
    match now_day - commit_day {
        0 => format!("Today {clock}"),
        1 => format!("Yesterday {clock}"),
        _ if year == civil_from_days(now_day).0 => {
            format!("{} {day}", MONTHS[(month - 1) as usize])
        }
        _ => format!("{year:04}-{month:02}-{day:02}"),
    }
}

/// Seconds since the epoch in UTC, plus the offset the date was written in.
fn parse_instant(iso: &str) -> Option<(i64, i64)> {
    let digits = |from: usize, to: usize| -> Option<i64> { iso.get(from..to)?.parse::<i64>().ok() };
    let year = digits(0, 4)?;
    let month = digits(5, 7)? as u32;
    let day = digits(8, 10)? as u32;
    let hour = digits(11, 13)?;
    let minute = digits(14, 16)?;
    let second = digits(17, 19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let tail = iso.get(19..).unwrap_or_default();
    let offset = match tail.find(['+', '-']) {
        Some(position) => {
            let sign = if tail.as_bytes()[position] == b'+' {
                1
            } else {
                -1
            };
            let hours = tail.get(position + 1..position + 3)?.parse::<i64>().ok()?;
            let minutes = tail.get(position + 4..position + 6)?.parse::<i64>().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
        // A missing offset, or `Z`, means UTC.
        None => 0,
    };
    let wall =
        days_from_civil(year, month, day) * SECONDS_PER_DAY + hour * 3600 + minute * 60 + second;
    // Git prints the commit's own clock time, so the instant is that time
    // shifted back to UTC; adding the offset again recovers the clock time.
    Some((wall - offset, offset))
}

/// Howard Hinnant's civil calendar conversions.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted = (month as i64 + 9) % 12;
    let day_of_year = (153 * shifted + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::{BranchKind, BranchName, GitPath};
    use std::time::Duration;

    fn row(oid: &str, parents: &[&str]) -> HistoryRow {
        HistoryRow {
            oid: CommitHash(oid.to_string()),
            parents: parents
                .iter()
                .map(|parent| CommitHash((*parent).to_string()))
                .collect(),
            author: "Ada Lovelace".into(),
            date: "2026-12-20T10:00:00+00:00".into(),
            subject: "Add the analysis engine".into(),
            decorations: String::new(),
        }
    }

    fn snapshot(history: Vec<HistoryRow>) -> Snapshot {
        Snapshot {
            root: PathBuf::from("/repo"),
            branch: history.first().map(|_| "main".to_string()),
            head: history.first().map(|first| first.oid.clone()),
            branches: Vec::new(),
            tags: Vec::new(),
            history,
            tips: Vec::new(),
            changes: Vec::new(),
            has_more: false,
        }
    }

    fn page(rows: Vec<HistoryRow>, has_more: bool) -> Result<HistoryPage, GitFailure> {
        Ok(HistoryPage { rows, has_more })
    }

    fn details_with(message: &str) -> Details {
        Details {
            message: message.to_string(),
            paths: Vec::new(),
        }
    }

    fn change(index: char, worktree: char, path: &str) -> WorkingTreeChange {
        WorkingTreeChange {
            index_status: index,
            worktree_status: worktree,
            path: GitPath::from(path),
            old_path: None,
        }
    }

    fn now_after(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn civil(day: i64, hour: i64, minute: i64) -> u64 {
        (day * SECONDS_PER_DAY + hour * 3600 + minute * 60) as u64
    }

    /// `m` merges `c` into `b`; both share root `a`. Git lists `c` before `b`
    /// because it is the newer side.
    fn merge_history() -> Vec<HistoryRow> {
        vec![
            row("m", &["b", "c"]),
            row("c", &["a"]),
            row("b", &["a"]),
            row("a", &[]),
        ]
    }

    fn loaded(history: Vec<HistoryRow>) -> (Session, LoadRequest) {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let request = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(request.generation, Ok(snapshot(history)));
        (session, request)
    }

    fn visible_oids(session: &Session) -> Vec<&str> {
        session
            .visible()
            .iter()
            .map(|index| session.history()[*index].oid.0.as_str())
            .collect()
    }

    #[test]
    fn stale_snapshot_responses_are_dropped() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let first = session.begin_load(PathBuf::from("/repo"));
        let second = session.begin_load(PathBuf::from("/other"));
        assert_ne!(first.generation, second.generation);

        assert_eq!(
            session.apply_snapshot(first.generation, Ok(snapshot(vec![row("a", &[])]))),
            Outcome::Stale
        );
        assert!(session.snapshot().is_none());
        assert!(session.is_loading());

        assert_eq!(
            session.apply_snapshot(second.generation, Ok(snapshot(vec![row("b", &[])]))),
            Outcome::Applied { replaced: true }
        );
        assert_eq!(session.selected_oid(), Some(&CommitHash("b".into())));
        assert!(!session.is_loading());
    }

    #[test]
    fn failed_switch_drops_the_previous_repository() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        let generation = session.begin_load(PathBuf::from("/elsewhere")).generation;
        assert_eq!(
            session.apply_snapshot(
                generation,
                Err(GitFailure::new("git status", "fatal: not a git repository"))
            ),
            Outcome::Failed
        );
        assert!(
            session.snapshot().is_none(),
            "another repository must not linger"
        );
        assert_eq!(session.failure(), Some("fatal: not a git repository"));
    }

    #[test]
    fn failed_refresh_keeps_the_previous_snapshot() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(
            generation,
            Err(GitFailure::new("git log", "fatal: bad revision")),
        );
        assert!(session.snapshot().is_some());
        assert_eq!(session.selected_oid(), Some(&CommitHash("a".into())));
        assert_eq!(session.failure(), Some("fatal: bad revision"));
    }

    #[test]
    fn failed_load_of_a_nested_repository_drops_the_previous_snapshot() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        // A nested repository shares the prefix of the current root but is
        // still another repository, so its failure must not leave this one on
        // screen and the target has to survive for a retry.
        let generation = session.begin_load(PathBuf::from("/repo/nested")).generation;
        assert_eq!(
            session.apply_snapshot(
                generation,
                Err(GitFailure::new("git log", "fatal: bad revision"))
            ),
            Outcome::Failed
        );
        assert!(
            session.snapshot().is_none(),
            "another repository must not linger"
        );
        assert_eq!(session.selected_index(), None);
        assert!(session.details().is_none());
        assert_eq!(session.load_target(), Path::new("/repo/nested"));
        assert_eq!(session.repository_label(), "nested");
    }

    #[test]
    fn a_refresh_keeps_the_selection_and_a_switch_starts_over() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);
        assert!(session.select(Some(1)));

        // Refreshing the same repository keeps the selection and asks for every
        // row already paged in, so paging in continues.
        let request = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(request.limit, HISTORY_PAGE.max(2));
        assert_eq!(session.selected_index(), Some(1));

        // A switch starts over instead of carrying them into the new target,
        // and drops the old snapshot so it cannot show while the new one loads.
        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.apply_details(&request, Ok(details_with("Add the analysis engine"))));
        let request = session.begin_load(PathBuf::from("/other"));
        assert_eq!(request.limit, HISTORY_PAGE);
        assert_eq!(session.selected_index(), None);
        assert!(
            session.snapshot().is_none(),
            "another repository must not linger"
        );
        assert!(session.details().is_none());
        assert!(session.is_loading());
        assert_eq!(session.load_target(), Path::new("/other"));
    }

    #[test]
    fn details_for_another_commit_are_ignored() {
        let (mut session, _) = loaded(vec![row("a", &[])]);

        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.details_pending(&CommitHash("a".into())));
        let stale = DetailsRequest {
            generation: request.generation,
            oid: CommitHash("gone".into()),
            sequence: request.sequence,
        };
        assert!(!session.apply_details(
            &stale,
            Ok(Details {
                message: "nope".into(),
                paths: Vec::new(),
            })
        ));
        assert!(session.details().is_none());

        assert!(session.apply_details(
            &request,
            Ok(Details {
                message: "Add the analysis engine".into(),
                paths: vec![GitPath::from("src/main.rs")],
            })
        ));
        assert!(session.details_current(&CommitHash("a".into())));
        assert_eq!(
            session.details().map(|details| details.paths.len()),
            Some(1)
        );
    }

    #[test]
    fn moving_the_selection_drops_the_details() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);

        let request = session.begin_details(CommitHash("a".into()));
        assert!(session.apply_details(&request, Ok(details_with("Add the analysis engine"))));
        assert!(session.details_current(&CommitHash("a".into())));

        assert!(session.select(Some(1)));
        assert!(
            session.details().is_none(),
            "the details belonged to commit a"
        );
        assert!(!session.details_pending(&CommitHash("a".into())));

        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.details_pending(&CommitHash("b".into())));
        assert!(session.select(Some(0)));
        let pending = session.details_pending(&CommitHash("b".into()));
        assert!(!pending, "a moved selection retires the request");
        assert!(!session.apply_details(&request, Ok(details_with("late"))));
        assert!(session.details().is_none());
    }

    #[test]
    fn an_older_response_for_the_same_commit_is_dropped() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);

        // a -> b -> a asks for the same commit twice in one generation, so only
        // the per-request sequence tells the two answers apart.
        let first = session.begin_details(CommitHash("a".into()));
        assert!(session.select(Some(1)));
        let second = session.begin_details(CommitHash("b".into()));
        assert!(session.select(Some(0)));
        let third = session.begin_details(CommitHash("a".into()));
        assert_ne!(first, third, "every request counts separately");

        assert!(!session.apply_details(&first, Ok(details_with("stale"))));
        assert!(!session.apply_details(&second, Ok(details_with("stale too"))));
        assert!(session.details().is_none());
        assert!(session.details_pending(&CommitHash("a".into())));
        assert!(session.apply_details(&third, Ok(details_with("fresh"))));
        assert!(session.details_current(&CommitHash("a".into())));
        let message = session.details().map(|details| details.message.clone());
        assert_eq!(message.as_deref(), Some("fresh"));
    }

    #[test]
    fn details_for_an_unselected_commit_are_dropped() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"])]);

        // The request is pending and the generation is current, but the commit
        // is not the one on screen.
        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.details_pending(&CommitHash("b".into())));
        assert!(!session.apply_details(&request, Ok(details_with("nope"))));
        assert!(session.details().is_none());
    }

    #[test]
    fn selection_moves_and_clamps_over_visible_rows() {
        let (mut session, _) = loaded(vec![row("a", &[]), row("b", &["a"]), row("c", &["b"])]);
        assert_eq!(visible_oids(&session), vec!["a", "b", "c"]);

        assert_eq!(session.selected_index(), Some(0));
        assert!(session.move_selection(1));
        assert_eq!(session.selected_index(), Some(1));
        assert!(session.move_selection(5));
        assert_eq!(session.selected_index(), Some(2));
        assert!(!session.move_selection(1), "already at the end");
        assert!(session.move_selection(-2));
        assert_eq!(session.selected_index(), Some(0));
        assert!(!session.move_selection(-1), "already at the start");
        assert_eq!(session.find_commit(&CommitHash("c".into())), Some(2));
        assert_eq!(session.selected_visible_position(), Some(0));
        assert!(!session.select_visible(3));
    }

    #[test]
    fn unborn_and_detached_are_distinguished() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(!session.is_unborn() && !session.is_detached());

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut empty = snapshot(Vec::new());
        empty.branch = Some("main".into());
        session.apply_snapshot(generation, Ok(empty));
        assert!(session.is_unborn());
        assert!(!session.is_detached());

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut detached = snapshot(vec![row("a", &[])]);
        detached.branch = None;
        session.apply_snapshot(generation, Ok(detached));
        assert!(session.is_detached());
        assert!(!session.is_unborn());
    }

    #[test]
    fn changes_are_grouped_in_display_order() {
        let changes = vec![
            change('M', ' ', "src/staged.rs"),
            change('M', 'M', "src/both.rs"),
            change('?', '?', "notes.txt"),
            change('U', 'U', "src/clash.rs"),
            change(' ', 'M', "src/unstaged.rs"),
        ];
        let groups = group_changes(&changes);
        let kinds: Vec<ChangeGroup> = groups.iter().map(|(group, _)| *group).collect();
        assert_eq!(
            kinds,
            vec![
                ChangeGroup::Conflicted,
                ChangeGroup::Staged,
                ChangeGroup::Unstaged,
                ChangeGroup::Untracked
            ]
        );
        let paths = |group: ChangeGroup| -> Vec<String> {
            groups
                .iter()
                .find(|(kind, _)| *kind == group)
                .map(|(_, entries)| entries.iter().map(|entry| entry.path.clone()).collect())
                .unwrap_or_default()
        };
        assert_eq!(
            paths(ChangeGroup::Staged),
            vec!["src/staged.rs", "src/both.rs"]
        );
        assert_eq!(
            paths(ChangeGroup::Unstaged),
            vec!["src/both.rs", "src/unstaged.rs"]
        );
        assert_eq!(paths(ChangeGroup::Conflicted), vec!["src/clash.rs"]);
        assert!(group_changes(&[]).is_empty());
    }

    #[test]
    fn failure_text_is_bounded_and_single_line() {
        let failure = GitFailure::new(
            "git log --oneline --max-count=201",
            "fatal: unable to access 'https://user:secret@example.com/repo.git/':\n  could not resolve host\u{7}",
        );
        let message = sanitize_failure(&failure.stderr);
        assert!(message.contains("<redacted-url>"));
        assert!(message.contains("could not resolve host"));
        assert!(!message.contains('\n'));
        assert!(!message.contains('\u{7}'));
        assert!(!message.contains("user:secret"));
        assert_eq!(sanitize_failure("   "), "Git reported no error details");
    }

    #[test]
    fn dates_follow_the_commit_offset() {
        // 2026-12-22T10:30:00+02:00 == 08:30 UTC, and 2026-12-22 is day 20809.
        let iso = "2026-12-22T10:30:00+02:00";
        let same_day = now_after(civil(20_809, 20, 0));
        assert_eq!(format_date(iso, same_day), "Today 10:30");

        let next_day = now_after(civil(20_810, 1, 0));
        assert_eq!(format_date(iso, next_day), "Yesterday 10:30");

        let earlier = now_after(civil(20_700, 1, 0));
        assert_eq!(format_date(iso, earlier), "Dec 22");

        let last_year = now_after(civil(17_000, 1, 0));
        assert_eq!(format_date(iso, last_year), "2026-12-22");

        assert_eq!(format_date("not a date", earlier), "not a date");
        assert_eq!(format_date("2026-01-02T03:04:05Z", earlier), "Jan 2");
    }

    #[test]
    fn ref_labels_drop_the_head_marker() {
        let labels = ref_labels("HEAD -> main, origin/main, tag: v1.0");
        assert_eq!(labels, vec!["main", "origin/main", "tag: v1.0"]);
        assert!(ref_labels("").is_empty());
    }

    #[test]
    fn graph_follows_the_loaded_history() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(session.graph().is_empty());
        assert_eq!(session.lane_count(), 0);
        assert!(session.visible().is_empty());

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(merge_history())));
        let lanes: Vec<usize> = session.graph().iter().map(|row| row.lane).collect();
        assert_eq!(lanes, vec![0, 1, 0, 0]);
        assert_eq!(session.lane_count(), 2);
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);

        let generation = session.begin_load(PathBuf::from("/elsewhere")).generation;
        assert!(
            session.graph().is_empty(),
            "a switch drops the layout at once"
        );
        session.apply_snapshot(generation, Ok(snapshot(vec![row("x", &[])])));
        assert_eq!(session.lane_count(), 1);
    }

    #[test]
    fn collapsing_a_merge_hides_its_side_branch_and_expanding_restores_it() {
        let (mut session, _) = loaded(merge_history());
        assert!(session.select(Some(1)), "select c on the folded side");
        assert!(!session.is_merge(1));
        assert!(!session.collapse(1), "a commit with one parent never folds");
        assert!(!session.toggle_fold(), "the selected row is not a merge");

        assert!(session.collapse(0));
        assert!(session.is_collapsed(0));
        assert_eq!(visible_oids(&session), vec!["m", "b", "a"]);
        assert_eq!(session.hidden_count(), 1);
        assert_eq!(
            session.selected_index(),
            Some(0),
            "the fold takes the selection along to the merge"
        );
        assert!(session.move_selection(1));
        assert_eq!(session.selected_index(), Some(2), "c is skipped");

        assert!(session.expand(0));
        assert!(!session.is_collapsed(0));
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);
        assert_eq!(
            session.selected_index(),
            Some(1),
            "expanding brings the selection back to where it was"
        );
        assert_eq!(session.hidden_count(), 0);
    }

    #[test]
    fn a_commit_only_reachable_through_the_folded_side_disappears_with_it() {
        let (mut session, _) = loaded(vec![
            row("m", &["b", "c"]),
            row("c", &["d"]),
            row("b", &["a"]),
            row("d", &[]),
            row("a", &[]),
        ]);
        assert!(session.collapse(0));
        assert_eq!(visible_oids(&session), vec!["m", "b", "a"]);
        assert_eq!(session.hidden_count(), 2);
        assert!(!session.collapse(0), "already collapsed");

        assert!(session.unfold_all());
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "d", "a"]);
        assert!(!session.unfold_all(), "nothing left to unfold");
    }

    #[test]
    fn a_ref_tip_on_the_folded_side_stays_visible() {
        let mut with_tip = snapshot(merge_history());
        with_tip.branches = vec![pitui_core::Branch {
            name: BranchName("side".into()),
            full_ref: "refs/heads/side".into(),
            kind: BranchKind::Local,
            head: CommitHash("c".into()),
            short_head: "c".into(),
            commit_date: String::new(),
            subject: String::new(),
            is_current: false,
        }];
        with_tip.tags = vec![Tag {
            name: "v1".into(),
            full_ref: "refs/tags/v1".into(),
            target: CommitHash("a".into()),
            short_target: "a".into(),
            date: String::new(),
            subject: String::new(),
            is_annotated: false,
        }];
        with_tip.tips = vec!["refs/heads/main".into(), "d".repeat(40), "not-a-tip".into()];

        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(with_tip));
        assert_eq!(session.tip_oids.len(), 4, "m, b, a and the raw stash id");
        assert!(session.collapse(0));
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);
    }

    #[test]
    fn fold_all_keeps_the_selection_on_screen_and_unfold_all_restores_it() {
        let (mut session, _) = loaded(vec![
            row("n", &["m", "e"]),
            row("e", &["d"]),
            row("d", &[]),
            row("m", &["b", "c"]),
            row("c", &["a"]),
            row("b", &["a"]),
            row("a", &[]),
        ]);
        assert!(session.select(Some(2)));
        assert!(session.fold_all());
        assert!(session.is_collapsed(0) && session.is_collapsed(3));
        assert!(!session.fold_all(), "every merge is already folded");
        assert_eq!(
            session.selected_index(),
            Some(0),
            "d was hidden, so the merge above it takes the selection"
        );

        assert!(session.unfold_all());
        assert_eq!(session.selected_index(), Some(2));
        assert_eq!(
            visible_oids(&session),
            vec!["n", "e", "d", "m", "c", "b", "a"]
        );
    }

    #[test]
    fn pages_append_to_the_chain_and_stale_pages_are_dropped() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(session.begin_page().is_none(), "nothing loaded yet");

        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut truncated = snapshot(vec![row("c", &["b"])]);
        truncated.has_more = true;
        truncated.tips = vec!["refs/heads/main".into()];
        session.apply_snapshot(generation, Ok(truncated));
        let request = session.begin_page().expect("more rows are announced");
        assert_eq!(request.tips, vec!["refs/heads/main".to_string()]);
        assert_eq!(request.skip, 1);
        assert_eq!(request.limit, HISTORY_PAGE);
        assert!(session.is_paging());
        assert!(
            session.begin_page().is_none(),
            "one page request is in flight at a time"
        );

        assert_eq!(
            session.apply_page(&request, page(vec![row("b", &["a"])], true)),
            Outcome::Applied { replaced: false }
        );
        assert!(!session.is_paging());
        assert_eq!(visible_oids(&session), vec!["c", "b"]);
        let lanes: Vec<usize> = session.graph().iter().map(|row| row.lane).collect();
        assert_eq!(lanes, vec![0, 0], "the page continues the open lane");
        assert!(session.has_more());

        let stale = session.begin_page().expect("has_more is still set");
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        session.apply_snapshot(generation, Ok(snapshot(merge_history())));
        assert_eq!(
            session.apply_page(&stale, page(vec![row("a", &[])], false)),
            Outcome::Stale,
            "a refresh retires the page request it replaced"
        );
        assert_eq!(visible_oids(&session), vec!["m", "c", "b", "a"]);
    }

    #[test]
    fn rows_a_page_repeats_are_dropped_with_a_notice() {
        let (mut session, _) = loaded(vec![row("c", &["b"]), row("b", &["a"])]);
        let mut more = session.loaded.clone().expect("loaded");
        more.has_more = true;
        session.loaded = Some(more);
        session.refold();

        let request = session.begin_page().expect("has_more");
        assert_eq!(
            session.apply_page(&request, page(vec![row("b", &["a"]), row("a", &[])], false)),
            Outcome::Applied { replaced: false }
        );
        assert_eq!(visible_oids(&session), vec!["c", "b", "a"]);
        assert_eq!(
            session.notice(),
            Some("Refs moved while more history was loading; refresh to reload the list.")
        );
        assert!(!session.has_more());
    }

    #[test]
    fn a_failed_page_reports_and_leaves_paging_available() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo")).generation;
        let mut truncated = snapshot(vec![row("c", &["b"])]);
        truncated.has_more = true;
        session.apply_snapshot(generation, Ok(truncated));

        let request = session.begin_page().expect("has_more");
        assert_eq!(
            session.apply_page(
                &request,
                Err(GitFailure::new("git log", "fatal: bad revision"))
            ),
            Outcome::Failed
        );
        assert_eq!(
            session.notice(),
            Some("Could not load more history: fatal: bad revision")
        );
        assert!(!session.is_paging());
        assert!(session.begin_page().is_some(), "the user can scroll again");
    }

    #[test]
    fn scope_and_first_parent_travel_with_every_load() {
        let (mut session, _) = loaded(vec![row("a", &[])]);
        assert_eq!(session.scope(), None);
        assert!(!session.first_parent());

        assert!(session.set_scope(Some(vec!["refs/heads/main".into()])));
        assert!(!session.set_scope(Some(vec!["refs/heads/main".into()])));
        assert!(session.toggle_first_parent());
        let request = session.begin_load(PathBuf::from("/repo"));
        assert_eq!(
            request.scope.as_deref(),
            Some(&["refs/heads/main".to_string()][..])
        );
        assert!(request.first_parent);
        assert_eq!(request.limit, HISTORY_PAGE.max(1));

        let request = session.begin_page();
        assert!(request.is_none(), "the whole history is loaded");

        // A switch drops the scope with the repository; the first-parent view
        // is a reading preference and stays.
        let request = session.begin_load(PathBuf::from("/other"));
        assert_eq!(request.scope, None);
        assert!(request.first_parent);
        assert_eq!(session.scope(), None);
    }

    #[test]
    fn repository_name_falls_back_to_the_whole_path() {
        assert_eq!(repository_name(Path::new("/home/me/pitui")), "pitui");
        assert_eq!(repository_name(Path::new("/")), "/");
    }
}
