//! The statistics page as plain data: the span asked for, the request in
//! flight with the flag that stops its Git, the answer or Git's words.
//!
//! Nothing here draws, runs Git or reads a clock: [`StatsState::begin_stats`]
//! takes the instant the span is measured back from, as the history pane takes
//! a page to load, and the answer is applied only while it is the request still
//! in flight. Cancelling sets the request's flag, which stops the Git running
//! it — a statistic over a long history is the one query here that takes long
//! enough to be worth stopping — and drops its answer when it comes anyway.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use pitui_git::desktop::stats_ops::{DirectoryHeat, Stats, StatsRequest as StatsCall, StatsScope};

use crate::state::Generation;

/// The most commits one statistic reads at the client's request; a longer
/// history is reported as truncated rather than counted as whole.
pub const STATS_LIMIT: usize = 20_000;

/// The authors the table lists before it says how many more there are.
pub const AUTHOR_ROWS: usize = 50;

/// Where the statistic starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatsOver {
    /// The current branch, from `HEAD`.
    #[default]
    Branch,
    /// Every ref: branches, tags, the stash and the remotes alike.
    All,
}

impl StatsOver {
    pub fn label(self) -> &'static str {
        match self {
            StatsOver::Branch => "Current branch",
            StatsOver::All => "All branches",
        }
    }

    pub fn scope(self) -> StatsScope {
        match self {
            StatsOver::Branch => StatsScope::Head,
            StatsOver::All => StatsScope::All,
        }
    }
}

/// How far back the statistic reaches, measured from the instant the page is
/// asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatsSpan {
    /// Everything the scope reaches.
    #[default]
    All,
    /// Twelve months.
    Year,
    /// Thirty days.
    Month,
    /// Seven days.
    Week,
}

impl StatsSpan {
    pub const ALL: [StatsSpan; 4] = [
        StatsSpan::All,
        StatsSpan::Year,
        StatsSpan::Month,
        StatsSpan::Week,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StatsSpan::All => "All time",
            StatsSpan::Year => "Last 12 months",
            StatsSpan::Month => "Last 30 days",
            StatsSpan::Week => "Last 7 days",
        }
    }

    /// The instant the span starts at, as strict ISO 8601 in UTC, which is
    /// what Git's `--since` reads; `None` for all time.
    pub fn since(self, now: SystemTime) -> Option<String> {
        let days = match self {
            StatsSpan::All => return None,
            StatsSpan::Year => 366,
            StatsSpan::Month => 30,
            StatsSpan::Week => 7,
        };
        let seconds = now
            .duration_since(UNIX_EPOCH)
            .map(|passed| passed.as_secs())
            .unwrap_or(0);
        Some(format!(
            "{}Z",
            iso_utc(seconds.saturating_sub(days * 86_400))
        ))
    }
}

/// One statistic asked for; the answer is applied only while this is the
/// request in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsRequest {
    pub generation: Generation,
    pub sequence: u64,
    pub scope: StatsScope,
    pub since: Option<String>,
}

impl StatsRequest {
    /// The request in the terms of `stats_ops`, with the limit this client
    /// reads.
    pub fn call(&self, limit: usize) -> StatsCall {
        StatsCall {
            scope: self.scope.clone(),
            since: self.since.clone(),
            until: None,
            limit,
        }
    }
}

/// A request on its way to Git, with the flag that stops it.
#[derive(Clone, Debug)]
pub struct StatsJob {
    pub request: StatsRequest,
    pub cancel: Arc<AtomicBool>,
}

/// The directory the heat map shows and the tiles it draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heat {
    /// The directory the tiles are directly under; the root is the empty path.
    pub directory: String,
    /// Its subdirectories by heat, most first; a directory without
    /// subdirectories has none.
    pub tiles: Vec<DirectoryHeat>,
    /// The directory itself, as the parent directory counts it; `None` at the
    /// root, which nothing counts separately.
    pub here: Option<DirectoryHeat>,
}

/// The statistics page: the span and the scope asked for, the request in
/// flight, the answer or the failure.
#[derive(Clone, Debug, Default)]
pub struct StatsState {
    over: StatsOver,
    span: StatsSpan,
    sequence: u64,
    running: Option<(StatsRequest, Arc<AtomicBool>)>,
    stats: Option<Stats>,
    failure: Option<String>,
    /// The directory the heat map shows, nearest-first path components from
    /// the root; empty at the root.
    zoom: Vec<String>,
}

impl StatsState {
    pub fn over(&self) -> StatsOver {
        self.over
    }

    pub fn span(&self) -> StatsSpan {
        self.span
    }

    /// The answer of the last request that landed; kept on screen while the
    /// next one runs.
    pub fn stats(&self) -> Option<&Stats> {
        self.stats.as_ref()
    }

    /// Why the last request failed, in Git's words or the page's own.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// The request in flight, if any.
    pub fn running(&self) -> Option<&StatsRequest> {
        self.running.as_ref().map(|(request, _)| request)
    }

    /// Changes the scope; the statistic on screen stays until the next request.
    pub fn set_over(&mut self, over: StatsOver) -> bool {
        let changed = self.over != over;
        self.over = over;
        changed
    }

    /// Changes the span; the statistic on screen stays until the next request.
    pub fn set_span(&mut self, span: StatsSpan) -> bool {
        let changed = self.span != span;
        self.span = span;
        changed
    }

    /// Starts a statistic over the scope and the span on screen, measured back
    /// from `now`. The same request already running is left alone, so Enter
    /// twice starts one; a different one stops the Git of the one it replaces. Nothing refuses a statistic: the scope is an enum and
    /// the span a date this module writes, so no typed text reaches Git.
    pub fn begin_stats(&mut self, generation: Generation, now: SystemTime) -> Option<StatsJob> {
        let request = StatsRequest {
            generation,
            sequence: self.sequence + 1,
            scope: self.over.scope(),
            since: self.span.since(now),
        };
        if self.running.as_ref().is_some_and(|(running, _)| {
            running.scope == request.scope && running.since == request.since
        }) {
            return None;
        }
        self.cancel_stats();
        let cancel = Arc::new(AtomicBool::new(false));
        self.sequence += 1;
        let job = StatsJob {
            request: request.clone(),
            cancel: cancel.clone(),
        };
        self.running = Some((request, cancel));
        self.failure = None;
        Some(job)
    }

    /// Stops the Git of the request in flight and forgets the request, so its
    /// answer is dropped if it comes anyway; `false` when none was. The
    /// statistic on screen stays.
    pub fn cancel_stats(&mut self) -> bool {
        let Some((_, cancel)) = self.running.take() else {
            return false;
        };
        cancel.store(true, Ordering::SeqCst);
        true
    }

    /// Applies the answer to `request`: the numbers, or the failure in Git's
    /// words. `false` when the request is no longer the one in flight —
    /// stopped, replaced by a newer one or begun before a repository switch —
    /// and nothing changes then. A new statistic shows the root directory.
    pub fn apply_stats(&mut self, request: &StatsRequest, outcome: Result<Stats, String>) -> bool {
        if self.running.as_ref().map(|(running, _)| running) != Some(request) {
            return false;
        }
        self.running = None;
        match outcome {
            Ok(stats) => {
                self.stats = Some(stats);
                self.failure = None;
                self.zoom.clear();
            }
            Err(failure) => {
                self.stats = None;
                self.failure = Some(failure);
            }
        }
        true
    }

    /// The directory the heat map shows and its tiles, from the statistic on
    /// screen; `None` before one landed.
    pub fn heat(&self) -> Option<Heat> {
        let stats = self.stats.as_ref()?;
        let directory = self.zoom.join("/");
        let here = (!directory.is_empty())
            .then(|| stats.directories.iter().find(|heat| heat.path == directory))
            .flatten()
            .cloned();
        let mut tiles: Vec<DirectoryHeat> = stats
            .directories
            .iter()
            .filter(|heat| parent_of(&heat.path) == Some(directory.as_str()))
            .cloned()
            .collect();
        tiles.sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.path.cmp(&b.path)));
        Some(Heat {
            directory,
            tiles,
            here,
        })
    }

    /// Shows the subdirectories of `path`, which the statistic lists; `false`
    /// when it does not, so nothing changes.
    pub fn zoom_into(&mut self, path: &str) -> bool {
        if self.zoom.join("/") == path {
            return false;
        }
        let listed = self
            .stats
            .as_ref()
            .is_some_and(|stats| stats.directories.iter().any(|heat| heat.path == path));
        if !listed {
            return false;
        }
        self.zoom = path
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        true
    }

    /// Shows the directory above the one on screen; `false` at the root.
    pub fn zoom_out(&mut self) -> bool {
        self.zoom.pop().is_some()
    }
}

/// The directory a path is directly under, as the statistic names directories;
/// the root is the empty path, and the root itself has no parent.
fn parent_of(path: &str) -> Option<&str> {
    if path.is_empty() {
        return None;
    }
    Some(match path.rfind('/') {
        Some(0) => "",
        Some(at) => &path[..at],
        None => "",
    })
}

/// `1970-01-01T00:00:00Z` for the instant `seconds` since the epoch, in UTC.
fn iso_utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// The proleptic Gregorian date of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u8, u8) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u8;
    let month = (if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    }) as u8;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: SystemTime = SystemTime::UNIX_EPOCH;

    fn running(state: &StatsState) -> &StatsRequest {
        state.running().unwrap()
    }

    #[test]
    fn a_span_opens_with_a_utc_instant_and_all_time_with_none() {
        assert_eq!(StatsSpan::All.since(NOW), None);
        let now = UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        assert_eq!(
            StatsSpan::Week.since(now).as_deref(),
            Some("2027-01-08T08:00:00Z")
        );
        assert_eq!(
            StatsSpan::Month.since(now).as_deref(),
            Some("2026-12-16T08:00:00Z")
        );
        assert_eq!(
            StatsSpan::Year.since(now).as_deref(),
            Some("2026-01-14T08:00:00Z")
        );
        assert_eq!(
            StatsSpan::Week.since(UNIX_EPOCH + std::time::Duration::from_secs(60)),
            Some("1970-01-01T00:00:00Z".to_string()),
            "before the epoch is clamped, not negative"
        );
    }

    #[test]
    fn the_calendar_round_trips_through_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(iso_utc(1_798_000_000), "2026-12-23T04:26:40");
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00");
    }

    #[test]
    fn a_request_carries_the_scope_and_the_span_and_a_flag_to_stop_it() {
        let mut state = StatsState::default();
        assert!(state.running().is_none());
        let job = state.begin_stats(Generation::first(), NOW).unwrap();
        assert_eq!(job.request.scope, StatsScope::Head);
        assert_eq!(job.request.since, None);
        assert_eq!(job.request.generation, Generation::first());
        assert!(!job.cancel.load(Ordering::SeqCst));
        assert_eq!(running(&state), &job.request);
        assert!(
            state.begin_stats(Generation::first(), NOW).is_none(),
            "the same one is left alone"
        );
        state.set_span(StatsSpan::Week);
        state.set_over(StatsOver::All);
        let next = state.begin_stats(Generation::first(), NOW).unwrap();
        assert_eq!(next.request.scope, StatsScope::All);
        assert!(next.request.since.is_some());
        assert_eq!(next.request.sequence, job.request.sequence + 1);
        assert!(
            job.cancel.load(Ordering::SeqCst),
            "the one replaced is stopped"
        );
        assert!(
            !next.cancel.load(Ordering::SeqCst),
            "the newer one keeps running"
        );
        assert_eq!(running(&state), &next.request);
        assert!(state.cancel_stats());
        assert!(next.cancel.load(Ordering::SeqCst));
        assert!(state.running().is_none());
    }

    #[test]
    fn an_answer_lands_only_for_the_request_in_flight() {
        let mut state = StatsState::default();
        let job = state.begin_stats(Generation::first(), NOW).unwrap();
        let stats = Stats::default();
        assert!(!state.apply_stats(
            &StatsRequest {
                sequence: 99,
                ..job.request.clone()
            },
            Ok(stats.clone())
        ));
        assert!(state.stats().is_none());
        assert!(state.apply_stats(&job.request, Ok(stats)));
        assert_eq!(state.stats().map(|stats| stats.commits), Some(0));
        assert!(state.running().is_none());
        assert!(
            !state.apply_stats(&job.request, Err("late".to_string())),
            "applied once"
        );
        assert_eq!(state.failure(), None);
        let job = state.begin_stats(Generation::first(), NOW).unwrap();
        assert!(state.apply_stats(&job.request, Err("not a git repository".to_string())));
        assert!(state.stats().is_none());
        assert_eq!(state.failure(), Some("not a git repository"));
    }

    #[test]
    fn cancelling_drops_the_answer_and_keeps_the_statistic_on_screen() {
        let mut state = StatsState::default();
        let job = state.begin_stats(Generation::first(), NOW).unwrap();
        assert!(state.cancel_stats());
        assert!(job.cancel.load(Ordering::SeqCst));
        assert!(state.running().is_none());
        assert!(!state.cancel_stats(), "nothing left to stop");
        assert!(!state.apply_stats(&job.request, Ok(Stats::default())));
        assert!(state.stats().is_none());
    }

    #[test]
    fn the_heat_map_zooms_into_listed_directories_and_out_again() {
        let mut state = StatsState::default();
        assert!(state.heat().is_none(), "nothing before an answer");
        let job = state.begin_stats(Generation::first(), NOW).unwrap();
        let stats = Stats {
            directories: vec![
                heat("src", 9, 4, 1),
                heat("src/desktop", 5, 3, 5),
                heat("src/git", 4, 1, 4),
                heat("docs", 2, 2, 2),
                heat("", 11, 6, 1),
                heat("src/desktop/deep", 1, 1, 1),
            ],
            ..Stats::default()
        };
        assert!(state.apply_stats(&job.request, Ok(stats)));
        let root = state.heat().unwrap();
        assert_eq!(root.directory, "");
        assert_eq!(root.here, None);
        assert_eq!(paths(&root.tiles), ["src", "docs"], "most first");
        assert_eq!(root.here, None);
        assert!(state.zoom_into("src"));
        let src = state.heat().unwrap();
        assert_eq!(src.directory, "src");
        assert_eq!(src.here, Some(heat("src", 9, 4, 1)));
        assert_eq!(paths(&src.tiles), ["src/desktop", "src/git"]);
        assert!(state.zoom_into("src/desktop"));
        let deep = state.heat().unwrap();
        assert_eq!(paths(&deep.tiles), ["src/desktop/deep"]);
        assert!(!state.zoom_into("nowhere"), "only what the statistic lists");
        assert!(state.zoom_out());
        assert_eq!(state.heat().unwrap().directory, "src");
        assert!(state.zoom_out());
        assert_eq!(state.heat().unwrap().directory, "");
        assert!(!state.zoom_out(), "the root has no parent");
        let job = state.begin_stats(Generation::first(), NOW).unwrap();
        assert!(state.zoom_into("src"));
        assert!(state.apply_stats(&job.request, Ok(Stats::default())));
        assert_eq!(
            state.heat().unwrap().directory,
            "",
            "a new answer shows the root"
        );
    }

    #[test]
    fn a_path_s_parent_is_named_as_the_statistic_names_it() {
        assert_eq!(parent_of(""), None);
        assert_eq!(parent_of("a.rs"), Some(""));
        assert_eq!(parent_of("src"), Some(""));
        assert_eq!(parent_of("src/x.rs"), Some("src"));
        assert_eq!(parent_of("src/desktop/x.rs"), Some("src/desktop"));
        assert_eq!(parent_of("/odd"), Some(""));
    }

    fn heat(path: &str, commits: u32, files: u32, own: u32) -> DirectoryHeat {
        DirectoryHeat {
            path: path.to_string(),
            commits,
            files,
            own_commits: own,
        }
    }

    fn paths(tiles: &[DirectoryHeat]) -> Vec<&str> {
        tiles.iter().map(|heat| heat.path.as_str()).collect()
    }
}
