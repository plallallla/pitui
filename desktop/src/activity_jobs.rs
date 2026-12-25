//! The network jobs the app runs — fetches and clones — as activities: how
//! they start, how their progress reaches the list, how a cancel reaches the
//! process, and what happens when they land. The app owns every job, so a
//! closed tab or window never cancels one; see [`crate::activity`] for the
//! list itself.
//!
//! A fetch of a repository that is already being fetched is not started again
//! by the automatic fetch: the one running counts for every tab of that
//! repository. A manual fetch is queued behind it instead, since the user
//! asked. A cancel kills the Git process and waits for it, so a `Cancelled`
//! row means the process is gone — never that a future was dropped.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use gpui::{AppContext as _, Context};

use pitui_git::desktop::remote_ops::{FetchError, FetchEvent, FetchReport, RefUpdate};

use crate::activity::{ActivityId, ActivityKind, ActivityState, Failure, ProgressLine};
use crate::app_state::AppState;
use crate::git_io;
use crate::state::Session;
use crate::tabs::WindowId;

/// How many network jobs run at once; the rest wait as `Queued` and start
/// as a slot frees.
pub(crate) const MAX_CONCURRENT: usize = 4;

/// How often the progress lines of a running job are read into the list.
pub(crate) const PROGRESS_POLL: Duration = Duration::from_millis(150);

/// How often the automatic fetch looks at the clock.
const AUTO_FETCH_POLL: Duration = Duration::from_secs(60);

/// What the clone dialog says of a clone that was stopped, by whether the
/// directory it made went with it.
const CANCELLED: &str = "Cancelled.";
const CANCELLED_REMOVED: &str = "Cancelled; the new directory was removed again.";

/// A job waiting for a free slot, by activity.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum QueuedJob {
    Fetch {
        root: PathBuf,
        remote: Option<String>,
        prune: bool,
    },
    Clone {
        cwd: PathBuf,
        url: String,
        target: PathBuf,
        /// The window that asked, where the clone opens once it landed.
        open_in: Option<WindowId>,
    },
}

/// The repository a fetch runs in, as the active tab of a window names it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FetchTarget {
    root: PathBuf,
    repo_key: PathBuf,
    label: String,
}

/// The remote a fetch of `session` means: the one the current branch tracks,
/// or every remote when the branch tracks none.
fn tracked_remote(session: &Session) -> Option<String> {
    session
        .current_branch_state()
        .and_then(|state| state.upstream.as_deref())
        .and_then(|upstream| upstream.strip_prefix("refs/remotes/"))
        .and_then(|tracking| tracking.split('/').next())
        .filter(|remote| !remote.is_empty())
        .map(str::to_string)
}

fn is_live(state: ActivityState) -> bool {
    matches!(
        state,
        ActivityState::Queued | ActivityState::Running | ActivityState::Cancelling
    )
}

/// The line a ref update reads as in the detail: Git's own flag and status,
/// the branch and the tracking ref, without anything the remote's URL knows.
fn update_line(update: &RefUpdate) -> String {
    let mut line = format!(
        "{} {}  {} -> {}",
        update.flag, update.status, update.source, update.reference
    );
    if let Some(note) = &update.note {
        line.push_str(&format!(" ({note})"));
    }
    line
}

impl AppState {
    /// Fetches for the active tab of `window`: the remote of the current
    /// branch, or every remote when `all` or the branch tracks none. Every
    /// remote also prunes the tracking refs that are gone there.
    pub(crate) fn fetch_window(&mut self, window: WindowId, all: bool, cx: &mut Context<Self>) {
        let Some(tab) = self
            .active_tab(window)
            .and_then(|tab| self.windows.tab(tab))
        else {
            return;
        };
        let Some(root) = tab.session.root().map(|root| root.to_path_buf()) else {
            return;
        };
        let remote = if all {
            None
        } else {
            tracked_remote(&tab.session)
        };
        let target = FetchTarget {
            root,
            repo_key: tab.worktree.repo.as_path().to_path_buf(),
            label: tab.session.repository_label(),
        };
        self.fetch_target(target, remote.clone(), remote.is_none(), false, cx);
    }

    /// Starts a fetch of `target` as an activity, or queues it behind the
    /// one running for the same repository; the automatic fetch leaves the
    /// running one alone and asks for nothing.
    pub(crate) fn fetch_target(
        &mut self,
        target: FetchTarget,
        remote: Option<String>,
        prune: bool,
        automatic: bool,
        cx: &mut Context<Self>,
    ) {
        if automatic && self.activity.active_for(&target.repo_key).is_some() {
            return;
        }
        let id = self.activity.enqueue(
            ActivityKind::Fetch {
                all: remote.is_none(),
                automatic,
            },
            target.label,
            Some(target.repo_key),
            remote.clone(),
            Instant::now(),
        );
        self.start_or_queue(
            id,
            QueuedJob::Fetch {
                root: target.root,
                remote,
                prune,
            },
            cx,
        );
    }

    /// Clones `url` into `target` as an activity that opens the result in
    /// `open_in`; the target is refused before anything runs when it is not
    /// empty, and only a directory Git created is removed on failure.
    pub(crate) fn clone_repo(
        &mut self,
        cwd: PathBuf,
        url: String,
        target: PathBuf,
        open_in: Option<WindowId>,
        cx: &mut Context<Self>,
    ) -> ActivityId {
        let name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = self.activity.enqueue(
            ActivityKind::Clone,
            name.clone(),
            None,
            Some(name),
            Instant::now(),
        );
        self.start_or_queue(
            id,
            QueuedJob::Clone {
                cwd,
                url,
                target,
                open_in,
            },
            cx,
        );
        id
    }

    /// Asks the process of activity `id` to stop: a queued job never starts,
    /// a running one is killed by its poller and reported cancelled.
    pub(crate) fn cancel_activity(&mut self, id: ActivityId, cx: &mut Context<Self>) {
        if !self.activity.request_cancel(id, Instant::now()) {
            return;
        }
        self.queued.remove(&id);
        if let Some(flag) = self.cancels.get(&id) {
            flag.store(true, Ordering::SeqCst);
        }
        cx.notify();
    }

    /// Runs the fetch of activity `id` again as a new activity of the same
    /// repository and remote — in a tab of that repository, an active one in
    /// some window first — or, for a fetch of every remote, of every remote
    /// again; `false` when there is nothing to retry or no tab of the
    /// repository is open any more.
    pub(crate) fn retry_activity(&mut self, id: ActivityId, cx: &mut Context<Self>) -> bool {
        let Some((ActivityKind::Fetch { .. }, remote, repo_key)) =
            self.activity.get(id).and_then(|activity| {
                Some((
                    activity.kind,
                    activity.remote.clone(),
                    activity.repo_key.clone()?,
                ))
            })
        else {
            return false;
        };
        let Some(&tab) = self.repo_tabs(&repo_key).first() else {
            return false;
        };
        let Some(tab) = self.windows.tab(tab) else {
            return false;
        };
        let Some(root) = tab.session.root().map(|root| root.to_path_buf()) else {
            return false;
        };
        self.fetch_target(
            FetchTarget {
                root,
                repo_key: tab.worktree.repo.as_path().to_path_buf(),
                label: tab.session.repository_label(),
            },
            remote.clone(),
            remote.is_none(),
            false,
            cx,
        );
        true
    }

    /// Forgets the finished activities; the live ones stay.
    pub(crate) fn clear_finished_activities(&mut self, cx: &mut Context<Self>) {
        self.activity.clear_finished();
        cx.notify();
    }

    /// Sets the automatic fetch interval — `None` switches it off — and keeps
    /// it in the settings file.
    pub(crate) fn set_auto_fetch(&mut self, minutes: Option<u32>, cx: &mut Context<Self>) {
        self.settings.auto_fetch_minutes = minutes.filter(|minutes| *minutes > 0);
        self.auto_fetched.clear();
        let _ = self.settings.save();
        cx.notify();
    }

    /// Starts the clock of the automatic fetch: every minute it looks at the
    /// active tab of every window and fetches a repository whose interval has
    /// passed, as an activity marked automatic. Nothing runs while the setting
    /// is off.
    pub(crate) fn start_auto_fetch(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AUTO_FETCH_POLL).await;
                if !this
                    .update(cx, |app, cx| app.auto_fetch_tick(cx))
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// One look at the clock; `false` once the app is gone.
    fn auto_fetch_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(interval) = self.settings.auto_fetch_interval() else {
            return true;
        };
        let now = Instant::now();
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut targets = Vec::new();
        for window in self.windows.ids() {
            let Some(tab) = self
                .active_tab(window)
                .and_then(|tab| self.windows.tab(tab))
            else {
                continue;
            };
            let repo_key = tab.worktree.repo.as_path().to_path_buf();
            if seen.contains(&repo_key) {
                continue;
            }
            seen.push(repo_key.clone());
            let Some(root) = tab.session.root().map(|root| root.to_path_buf()) else {
                continue;
            };
            targets.push(FetchTarget {
                root,
                repo_key,
                label: tab.session.repository_label(),
            });
        }
        for target in targets {
            if self
                .auto_fetched
                .get(&target.repo_key)
                .is_some_and(|last| now.duration_since(*last) < interval)
            {
                continue;
            }
            self.auto_fetched.insert(target.repo_key.clone(), now);
            self.fetch_target(target, None, false, true, cx);
        }
        true
    }

    /// Starts the job now, or leaves it queued when every slot is taken.
    fn start_or_queue(&mut self, id: ActivityId, job: QueuedJob, cx: &mut Context<Self>) {
        let running = self
            .activity
            .live()
            .filter(|activity| !matches!(activity.state, ActivityState::Queued))
            .count();
        if running >= MAX_CONCURRENT {
            self.queued.insert(id, job);
        } else {
            self.start_job(id, job, cx);
        }
        cx.notify();
    }

    /// Runs the job: the Git process on the background executor, its progress
    /// through a channel into the list, and the answer back here.
    fn start_job(&mut self, id: ActivityId, job: QueuedJob, cx: &mut Context<Self>) {
        self.activity.start(id, Instant::now());
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancels.insert(id, cancel.clone());
        let (events, progress) = mpsc::channel();
        match job {
            QueuedJob::Fetch {
                root,
                remote,
                prune,
            } => {
                let task = cx.background_spawn(git_io::fetch(root, remote, prune, cancel, events));
                cx.spawn(async move |this, cx| {
                    let outcome = task.await;
                    _ = this.update(cx, |app, cx| app.finish_fetch(id, outcome, cx));
                })
                .detach();
            }
            QueuedJob::Clone {
                cwd,
                url,
                target,
                open_in,
            } => {
                let task = cx.background_spawn(git_io::clone(cwd, url, target, cancel, events));
                cx.spawn(async move |this, cx| {
                    let outcome = task.await;
                    _ = this.update(cx, |app, cx| app.finish_clone(id, open_in, outcome, cx));
                })
                .detach();
            }
        }
        self.poll_progress(id, progress, cx);
    }

    /// Reads the progress channel into the list every [`PROGRESS_POLL`] until
    /// the activity is no longer live.
    fn poll_progress(
        &mut self,
        id: ActivityId,
        progress: mpsc::Receiver<FetchEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_POLL).await;
                let mut events = Vec::new();
                while let Ok(event) = progress.try_recv() {
                    events.push(event);
                }
                let live = this
                    .update(cx, |app, cx| {
                        for event in events.drain(..) {
                            app.activity_event(id, event);
                        }
                        let live = app
                            .activity
                            .get(id)
                            .is_some_and(|activity| is_live(activity.state));
                        if live {
                            cx.notify();
                        }
                        live
                    })
                    .unwrap_or(false);
                if !live {
                    break;
                }
            }
        })
        .detach();
    }

    /// One progress line of a running job into the list.
    fn activity_event(&mut self, id: ActivityId, event: FetchEvent) {
        match event {
            FetchEvent::Progress(progress) => self.activity.progress(
                id,
                ProgressLine {
                    phase: progress.phase.label().to_string(),
                    percent: progress.percent,
                    detail: progress.detail,
                },
            ),
            FetchEvent::Update(update) => self.activity.note(id, update_line(&update)),
            FetchEvent::Note(line) => self.activity.note(id, line),
        }
    }

    /// Applies Git's answer to the fetch of activity `id`: a fetch that landed
    /// reloads every tab of the repository, so the remote refs, the upstream
    /// counts and the history follow; a cancelled or failed one changes
    /// nothing but the list. A queued job takes the freed slot.
    fn finish_fetch(
        &mut self,
        id: ActivityId,
        outcome: Result<FetchReport, FetchError>,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let repo_key = self
            .activity
            .get(id)
            .and_then(|activity| activity.repo_key.clone());
        self.cancels.remove(&id);
        let mut landed = false;
        match &outcome {
            Ok(report) => {
                let count = report.updates.len();
                let summary = if count == 0 {
                    "Up to date".to_string()
                } else {
                    format!("{count} update{}", if count == 1 { "" } else { "s" })
                };
                for update in &report.updates {
                    self.activity.note(id, update_line(update));
                }
                self.activity.finish(id, Ok(Some(summary)), now);
                landed = true;
            }
            Err(FetchError::Cancelled) => {
                self.activity
                    .note(id, "Cancelled: the Git process was stopped.");
                self.activity.cancelled(id, now);
            }
            Err(error) => {
                let failure = failure_of(&error.kind(), &error_message(error));
                self.activity.finish(id, Err(failure), now);
            }
        }
        if landed && let Some(key) = repo_key {
            for tab in self.repo_tabs(&key) {
                if self
                    .windows
                    .tab(tab)
                    .is_some_and(|tab| !tab.session.is_loading())
                {
                    self.load(tab, cx);
                }
            }
        }
        self.pump_queued(cx);
        cx.notify();
    }

    /// Applies Git's answer to the clone of activity `id`: a clone that landed
    /// goes to the front of the manager's list — whichever window asked for it,
    /// and whether or not the manager is open — and opens in the window that
    /// asked for it; a failure leaves the list to say why, the target only when
    /// Git had created it, and the manager's dialog, if open, shows the same
    /// words with the form still filled.
    fn finish_clone(
        &mut self,
        id: ActivityId,
        open_in: Option<WindowId>,
        outcome: Result<
            pitui_git::desktop::remote_ops::CloneReport,
            pitui_git::desktop::remote_ops::CloneError,
        >,
        cx: &mut Context<Self>,
    ) {
        use pitui_git::desktop::remote_ops::CloneError;
        let now = Instant::now();
        self.cancels.remove(&id);
        let mut path = None;
        let mut to_dialog = Ok(());
        match &outcome {
            Ok(report) => {
                self.activity
                    .finish(id, Ok(Some("Cloned".to_string())), now);
                path = Some(report.path.clone());
            }
            Err(CloneError::Cancelled(cleaned_up)) => {
                self.activity
                    .note(id, "Cancelled: the Git process was stopped.");
                self.activity.cancelled(id, now);
                to_dialog = Err(if *cleaned_up {
                    CANCELLED_REMOVED.to_string()
                } else {
                    CANCELLED.to_string()
                });
            }
            Err(error) => {
                let mut message = clone_message(error);
                if error.cleaned_up() {
                    message.push_str(" The new directory was removed again.");
                }
                let failure = failure_of(&error.kind(), &message);
                to_dialog = Err(failure.message.clone());
                self.activity.finish(id, Err(failure), now);
            }
        }
        self.pump_queued(cx);
        let landed = path.clone();
        self.manager().update(cx, |manager, _| match landed {
            Some(path) => manager.clone_landed(&path, crate::manager::now()),
            None => manager.clone_ended(to_dialog),
        });
        if let (Some(window), Some(path)) = (open_in, path) {
            self.bring_to_front(window, cx);
            self.open_path(window, path, true, cx);
        }
        cx.notify();
    }

    /// Starts the queued jobs that a freed slot allows.
    fn pump_queued(&mut self, cx: &mut Context<Self>) {
        let running = self.activity.live_count() - self.queued.len();
        let mut slots = MAX_CONCURRENT.saturating_sub(running);
        let next: Vec<(ActivityId, QueuedJob)> = self
            .activity
            .live()
            .filter_map(|activity| {
                self.queued
                    .get(&activity.id)
                    .map(|job| (activity.id, job.clone()))
            })
            .collect();
        for (id, job) in next {
            if slots == 0 {
                break;
            }
            self.queued.remove(&id);
            self.start_job(id, job, cx);
            slots -= 1;
        }
    }
}

/// The failure the list shows: its kind, Git's words scrubbed, and what the
/// user can do about it.
fn failure_of(kind: &pitui_git::desktop::remote_ops::FailureKind, message: &str) -> Failure {
    use pitui_git::desktop::remote_ops::FailureKind;
    let label = match kind {
        FailureKind::Auth => "Authentication",
        FailureKind::HostKey => "Host key",
        FailureKind::Network => "Network",
        FailureKind::Timeout => "Timeout",
        FailureKind::NotFound => "Not found",
        FailureKind::Other => "Git",
    };
    Failure {
        kind: label.to_string(),
        message: crate::activity::sanitize(message),
        hint: kind.hint().to_string(),
    }
}

/// What a failed fetch says: Git's stderr, scrubbed, or the kind's own word
/// when Git said nothing.
fn error_message(error: &FetchError) -> String {
    match error {
        FetchError::Git(failure) => failure.stderr.clone(),
        FetchError::Timeout => "Git did not finish in time.".to_string(),
        FetchError::Cancelled => String::new(),
    }
}

fn clone_message(error: &pitui_git::desktop::remote_ops::CloneError) -> String {
    use pitui_git::desktop::remote_ops::CloneError;
    match error {
        CloneError::Invalid(remote) => remote.to_string(),
        CloneError::TargetNotEmpty(_) => {
            "The target directory exists and is not empty; nothing in it was touched.".to_string()
        }
        CloneError::Git(failure, _) => failure.stderr.clone(),
        CloneError::Timeout(_) => "Git did not finish in time.".to_string(),
        CloneError::Cancelled(_) => String::new(),
    }
}
