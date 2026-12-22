//! UI-free state for the desktop client.
//!
//! Everything in this module is plain data so the rules that matter — stale
//! response guards, selection, change grouping, date and failure formatting —
//! stay testable without a GPUI context.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pitui_core::{Branch, BranchKind, CommitHash, WorkingTreeChange};
use pitui_git::GitFailure;
use pitui_git::desktop::{Details, HistoryRow, Snapshot};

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
    pub limit: usize,
    pub pane: Pane,
    selected: Option<usize>,
    details: Option<Details>,
    details_oid: Option<CommitHash>,
    details_request: Option<DetailsRequest>,
    details_sequence: u64,
    details_failure: Option<String>,
    notice: Option<String>,
    copied: bool,
}

impl Session {
    pub fn initial(target: PathBuf) -> Self {
        Self {
            generation: Generation(0),
            target,
            loaded: None,
            loading: false,
            failure: None,
            limit: HISTORY_PAGE,
            pane: Pane::History,
            selected: None,
            details: None,
            details_oid: None,
            details_request: None,
            details_sequence: 0,
            details_failure: None,
            notice: None,
            copied: false,
        }
    }

    /// Invalidates every response in flight and marks the next load. A refresh
    /// of the repository on screen keeps its data and selection; any other
    /// target drops them at once, so the old repository never shows while the
    /// new one loads and a failed switch still has `target` to retry against.
    pub fn begin_load(&mut self, target: PathBuf) -> Generation {
        if self
            .loaded
            .as_ref()
            .is_none_or(|snapshot| snapshot.root != target)
        {
            self.clear_repository();
            self.limit = HISTORY_PAGE;
        }
        self.generation.0 += 1;
        self.target = target;
        self.loading = true;
        self.notice = None;
        self.copied = false;
        self.details_request = None;
        self.generation
    }

    fn clear_repository(&mut self) {
        self.loaded = None;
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
                self.loaded = Some(snapshot);
                self.failure = None;
                self.clear_details();
                let len = self
                    .loaded
                    .as_ref()
                    .map_or(0, |snapshot| snapshot.history.len());
                self.selected = if len == 0 {
                    None
                } else {
                    Some(
                        previous_oid
                            .and_then(|oid| self.find_commit(&oid))
                            .unwrap_or(0),
                    )
                };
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

    /// Grows the page and reports whether a reload is worth starting.
    pub fn load_more(&mut self) -> bool {
        if !self.has_more() {
            return false;
        }
        self.limit += HISTORY_PAGE;
        true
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

    pub fn move_selection(&mut self, delta: isize) -> bool {
        if self.history().is_empty() {
            return false;
        }
        let Some(current) = self.selected else {
            return self.select(Some(0));
        };
        let len = self.history().len() as isize;
        let next = (current as isize + delta).clamp(0, len - 1);
        self.select(Some(next as usize))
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

pub fn branches_of_kind(snapshot: &Snapshot, kind: BranchKind) -> Vec<&Branch> {
    snapshot
        .branches
        .iter()
        .filter(|branch| branch.kind == kind)
        .collect()
}

pub fn find_commit(history: &[HistoryRow], oid: &CommitHash) -> Option<usize> {
    history.iter().position(|row| &row.oid == oid)
}

/// Assigns every row a lane derived from its parents so the history gutter can
/// draw a real (if simplified) graph: the first parent keeps the lane, extra
/// parents open new ones, and lanes free themselves when their commit appears.
pub fn graph(history: &[HistoryRow]) -> Vec<usize> {
    let mut waiting: Vec<Option<CommitHash>> = Vec::new();
    let mut lanes = Vec::with_capacity(history.len());
    for row in history {
        let mut lane = waiting
            .iter()
            .position(|slot| slot.as_ref() == Some(&row.oid));
        if lane.is_none() {
            lane = Some(
                waiting
                    .iter()
                    .position(|slot| slot.is_none())
                    .unwrap_or(waiting.len()),
            );
            if lane == Some(waiting.len()) {
                waiting.push(None);
            }
        }
        let lane = lane.unwrap_or(0);
        for (index, slot) in waiting.iter_mut().enumerate() {
            if index != lane && slot.as_ref() == Some(&row.oid) {
                *slot = None;
            }
        }
        waiting[lane] = row.parents.first().cloned();
        for parent in row.parents.iter().skip(1) {
            if waiting.iter().any(|slot| slot.as_ref() == Some(parent)) {
                continue;
            }
            let slot = waiting
                .iter()
                .position(|slot| slot.is_none())
                .unwrap_or(waiting.len());
            if slot == waiting.len() {
                waiting.push(None);
            }
            waiting[slot] = Some(parent.clone());
        }
        lanes.push(lane);
    }
    lanes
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
    use pitui_core::{BranchName, GitPath};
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
            history,
            changes: Vec::new(),
            has_more: false,
        }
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

    #[test]
    fn stale_snapshot_responses_are_dropped() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let first = session.begin_load(PathBuf::from("/repo"));
        let second = session.begin_load(PathBuf::from("/other"));

        assert_eq!(
            session.apply_snapshot(first, Ok(snapshot(vec![row("a", &[])]))),
            Outcome::Stale
        );
        assert!(session.snapshot().is_none());
        assert!(session.is_loading());

        assert_eq!(
            session.apply_snapshot(second, Ok(snapshot(vec![row("b", &[])]))),
            Outcome::Applied { replaced: true }
        );
        assert_eq!(session.selected_oid(), Some(&CommitHash("b".into())));
        assert!(!session.is_loading());
    }

    #[test]
    fn failed_switch_drops_the_previous_repository() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        let generation = session.begin_load(PathBuf::from("/elsewhere"));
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
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        let generation = session.begin_load(PathBuf::from("/repo"));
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
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

        // A nested repository shares the prefix of the current root but is
        // still another repository, so its failure must not leave this one on
        // screen and the target has to survive for a retry.
        let generation = session.begin_load(PathBuf::from("/repo/nested"));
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
    fn switching_repositories_drops_the_selection_and_the_page_size() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo"));
        let mut truncated = snapshot(vec![row("a", &[]), row("b", &["a"])]);
        truncated.has_more = true;
        session.apply_snapshot(generation, Ok(truncated));
        assert!(session.select(Some(1)));
        assert!(session.load_more());
        assert_eq!(session.limit, HISTORY_PAGE * 2);

        // Refreshing the same repository keeps both, so paging in continues.
        session.begin_load(PathBuf::from("/repo"));
        assert_eq!(session.selected_index(), Some(1));
        assert_eq!(session.limit, HISTORY_PAGE * 2);

        // A switch starts over instead of carrying them into the new target,
        // and drops the old snapshot so it cannot show while the new one loads.
        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.apply_details(&request, Ok(details_with("Add the analysis engine"))));
        session.begin_load(PathBuf::from("/other"));
        assert_eq!(session.selected_index(), None);
        assert_eq!(session.limit, HISTORY_PAGE);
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
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(vec![row("a", &[])])));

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
        let history = vec![row("a", &[]), row("b", &["a"])];
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(history)));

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
        let history = vec![row("a", &[]), row("b", &["a"])];
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(history)));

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
        let history = vec![row("a", &[]), row("b", &["a"])];
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(history)));

        // The request is pending and the generation is current, but the commit
        // is not the one on screen.
        let request = session.begin_details(CommitHash("b".into()));
        assert!(session.details_pending(&CommitHash("b".into())));
        assert!(!session.apply_details(&request, Ok(details_with("nope"))));
        assert!(session.details().is_none());
    }

    #[test]
    fn selection_moves_and_clamps() {
        let history = vec![row("a", &[]), row("b", &["a"]), row("c", &["b"])];
        let mut session = Session::initial(PathBuf::from("/repo"));
        let generation = session.begin_load(PathBuf::from("/repo"));
        session.apply_snapshot(generation, Ok(snapshot(history)));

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
    }

    #[test]
    fn unborn_and_detached_are_distinguished() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(!session.is_unborn() && !session.is_detached());

        let generation = session.begin_load(PathBuf::from("/repo"));
        let mut empty = snapshot(Vec::new());
        empty.branch = Some("main".into());
        session.apply_snapshot(generation, Ok(empty));
        assert!(session.is_unborn());
        assert!(!session.is_detached());

        let generation = session.begin_load(PathBuf::from("/repo"));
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
    fn lanes_follow_parents() {
        let linear = graph(&[row("c", &["b"]), row("b", &["a"]), row("a", &[])]);
        assert_eq!(linear, vec![0, 0, 0]);

        let merge = graph(&[
            row("m", &["b", "c"]),
            row("c", &["a"]),
            row("b", &["a"]),
            row("a", &[]),
        ]);
        assert_eq!(merge, vec![0, 1, 0, 0]);

        let forked = graph(&[row("y", &["x"]), row("x", &[])]);
        assert_eq!(forked, vec![0, 0]);
    }

    #[test]
    fn repository_name_falls_back_to_the_whole_path() {
        assert_eq!(repository_name(Path::new("/home/me/pitui")), "pitui");
        assert_eq!(repository_name(Path::new("/")), "/");
        assert_eq!(
            branches_of_kind(
                &Snapshot {
                    branches: Vec::new(),
                    ..snapshot(Vec::new())
                },
                BranchKind::Remote
            )
            .len(),
            0
        );
        let named = pitui_core::Branch {
            name: BranchName("feature".into()),
            full_ref: "refs/heads/feature".into(),
            kind: BranchKind::Local,
            head: CommitHash("a".into()),
            short_head: "a".into(),
            commit_date: String::new(),
            subject: String::new(),
            is_current: false,
        };
        let mut with_branch = snapshot(Vec::new());
        with_branch.branches = vec![named];
        assert_eq!(branches_of_kind(&with_branch, BranchKind::Local).len(), 1);
    }

    #[test]
    fn load_more_grows_the_page_until_history_is_exhausted() {
        let mut session = Session::initial(PathBuf::from("/repo"));
        assert!(!session.load_more());
        let generation = session.begin_load(PathBuf::from("/repo"));
        let mut truncated = snapshot(vec![row("a", &[])]);
        truncated.has_more = true;
        session.apply_snapshot(generation, Ok(truncated));
        assert!(session.load_more());
        assert_eq!(session.limit, HISTORY_PAGE * 2);
    }
}
