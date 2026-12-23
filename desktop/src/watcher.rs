//! Turns external file-system changes into refresh requests.
//!
//! Git itself, another client, an editor or a build may write to the worktree,
//! to the git-dir or to the common-dir every worktree shares at any moment.
//! `notify` reports those writes on its own thread; this module keeps one flag
//! per worktree and coalesces the events into a single refresh once they have
//! gone quiet for [`QUIET`]. An event the watcher could not deliver counts as
//! a change too, so a lost event never leaves stale data on screen.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};

/// Writes closer together than this are treated as one change.
pub const QUIET: Duration = Duration::from_millis(200);
/// How often the application moves the flag into the coalescer.
pub const POLL: Duration = Duration::from_millis(100);

/// Timing rule of the refresh: a change is due once no event has arrived for
/// `quiet`, and the events of a refresh already running count towards the next.
#[derive(Debug)]
pub struct Coalesce {
    quiet: Duration,
    /// When the last event arrived; `None` while nothing is pending.
    last: Option<Instant>,
}

impl Coalesce {
    pub fn new(quiet: Duration) -> Self {
        Self { quiet, last: None }
    }

    pub fn event(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// Reports whether a refresh is due; a due refresh stops being pending.
    pub fn due(&mut self, now: Instant) -> bool {
        match self.last {
            Some(last) if now.saturating_duration_since(last) >= self.quiet => {
                self.last = None;
                true
            }
            _ => false,
        }
    }

    /// Forgets the pending change without refreshing.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Watches the three places Git writes to for one worktree. Dropping it stops
/// watching; the flag is shared with the watcher's callback thread.
pub struct WorktreeWatcher {
    watcher: Option<RecommendedWatcher>,
    changed: Arc<AtomicBool>,
    coalesce: Coalesce,
}

impl WorktreeWatcher {
    /// Watches `root` (the whole worktree), `git_dir` and `common_dir`. When
    /// no watcher can be created the refresh falls back to the manual one.
    pub fn new(root: &Path, git_dir: &Path, common_dir: &Path) -> Self {
        let changed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&changed);
        let watcher = notify::recommended_watcher(move |_| {
            // Every outcome, including an error, means "look again".
            flag.store(true, Ordering::Release);
        })
        .ok();
        let mut this = Self {
            watcher,
            changed,
            coalesce: Coalesce::new(QUIET),
        };
        if let Some(watcher) = &mut this.watcher {
            for path in [root, git_dir, common_dir] {
                let _ = watcher.watch(path, RecursiveMode::Recursive);
            }
        }
        this
    }

    /// Moves an event that arrived since the last call into the coalescer.
    pub fn poll(&mut self, now: Instant) {
        if self.changed.swap(false, Ordering::AcqRel) {
            self.coalesce.event(now);
        }
    }

    /// Whether the writes have gone quiet and a refresh is due now.
    pub fn due(&mut self, now: Instant) -> bool {
        self.poll(now);
        self.coalesce.due(now)
    }

    /// A refresh has been started for the pending change.
    pub fn reset(&mut self) {
        self.coalesce.reset();
    }

    /// The change could not be handled now; it counts again from `now`.
    pub fn defer(&mut self, now: Instant) {
        self.coalesce.event(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    #[test]
    fn a_refresh_is_due_once_the_writes_go_quiet() {
        let start = Instant::now();
        let mut coalesce = Coalesce::new(ms(200));
        assert!(coalesce.last.is_none());
        assert!(!coalesce.due(start));

        coalesce.event(start);
        assert!(coalesce.last.is_some());
        assert!(
            !coalesce.due(start + ms(199)),
            "still inside the quiet period"
        );

        coalesce.event(start + ms(150));
        assert!(
            !coalesce.due(start + ms(300)),
            "the second write restarted the clock"
        );
        assert!(coalesce.due(start + ms(350)));
        assert!(coalesce.last.is_none(), "one refresh per burst");
        assert!(!coalesce.due(start + ms(10_000)));
    }

    #[test]
    fn a_reset_drops_the_pending_change() {
        let start = Instant::now();
        let mut coalesce = Coalesce::new(ms(200));
        coalesce.event(start);
        coalesce.reset();
        assert!(coalesce.last.is_none());
        assert!(!coalesce.due(start + ms(1_000)));
    }

    #[test]
    fn the_watcher_reports_writes_under_every_watched_directory() {
        let repo = tempfile::tempdir().expect("tempdir");
        let root = repo.path().join("worktree");
        let git_dir = root.join(".git");
        std::fs::create_dir_all(git_dir.join("objects")).expect("mkdir");
        let common_dir = git_dir.clone();
        let mut watcher = WorktreeWatcher::new(&root, &git_dir, &common_dir);
        if watcher.watcher.is_none() {
            return;
        }

        let start = Instant::now();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main").expect("write");
        let mut seen = false;
        for _ in 0..50 {
            std::thread::sleep(ms(20));
            watcher.poll(Instant::now());
            if watcher.coalesce.last.is_some() {
                seen = true;
                break;
            }
        }
        assert!(seen, "a write to the git-dir must reach the flag");
        assert!(watcher.due(start + ms(1_000)));
        assert!(!watcher.due(start + ms(2_000)));
    }
}
