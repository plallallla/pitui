//! The push and pull dialogs as plain data: what the push dialog lists and
//! what it asks Git to do, how the pull dialog names its strategy and its
//! autostash, where each is, and the sentences the results read as. Nothing
//! here runs Git; [`crate::git_io`] does, as activities
//! ([`crate::activity_jobs`]), and the answers come back through
//! [`PushDraft::apply_plan`], [`PushDraft::finish`] and [`PullDraft::finish`].
//!
//! Two rules carry the push dialog. A push never turns into a forced one by
//! itself: a row Git would reject for a non-fast-forward goes through only
//! when the user ticks the protection, and the lease then names the commit the
//! remote was at when the plan was shown — a remote that moved since is
//! refused by Git itself. And the preview is Git's own answer to a dry run,
//! never a guess from the counts: what the rows say is what `git push
//! --dry-run` said it would do, and every change of the selection or the
//! options asks again before the button frees.

use pitui_core::CommitHash;
use pitui_git::desktop::Refs;
use pitui_git::desktop::ref_ops::{BranchState, Track};
use pitui_git::desktop::sync_ops::{
    Autostash, Lease, PullOptions, PullOutcome, PullReport, PullStrategy, PushOptions, PushOutcome,
    PushReport, PushTarget, PushUpdate,
};

use crate::activity::ActivityId;

/// Where a sync dialog is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPhase {
    /// Git is asked what the push would do; the rows show what was known
    /// before.
    Planning,
    /// The plan is on screen; the user decides.
    Ready,
    /// The job is an activity; its id names the row in the activity list.
    Running(ActivityId),
    /// Git answered; the result is on screen.
    Done,
}

/// A local branch the push dialog lists, with what decides whether it is
/// picked and what a lease would have to name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushCandidate {
    /// The short name of the local branch.
    pub name: String,
    /// The branch on the remote it goes to: the upstream's name when there is
    /// one, else the same name.
    pub to: String,
    /// The full ref of the tracking branch, `refs/remotes/origin/main`.
    pub upstream: Option<String>,
    pub track: Track,
    /// The commit the tracking ref was at as of the last fetch; what a lease
    /// names. `None` when the tracking ref is gone or was never fetched.
    pub remote_oid: Option<CommitHash>,
    pub selected: bool,
}

impl PushCandidate {
    /// The branch as the dialog lists it, picked when there is something to
    /// push or no upstream yet; a branch that is only behind or up to date is
    /// listed unpicked.
    pub fn new(
        name: &str,
        upstream: Option<&str>,
        track: Track,
        remote_oid: Option<CommitHash>,
    ) -> Self {
        let to = remote_branch(upstream).unwrap_or_else(|| name.to_string());
        let selected = match track {
            Track::UpToDate | Track::Behind(_) => false,
            Track::None | Track::Gone | Track::Ahead(_) | Track::Diverged { .. } => true,
        };
        Self {
            name: name.to_string(),
            to,
            upstream: upstream.map(str::to_string),
            track,
            remote_oid,
            selected,
        }
    }

    /// What Git is asked to push.
    pub fn target(&self) -> PushTarget {
        PushTarget::Branch {
            name: self.name.clone(),
            to: (self.to != self.name).then(|| self.to.clone()),
        }
    }

    /// The lease that lets the push rewrite this branch: the remote ref and
    /// the commit it has to be at. `None` without a known tracking commit, in
    /// which case Git would refuse the rewrite whatever the dialog says.
    pub fn lease(&self) -> Option<Lease> {
        self.remote_oid.clone().map(|expected| Lease {
            reference: format!("refs/heads/{}", self.to),
            expected,
        })
    }
}

/// The branch a tracking ref names: `feature/x` for
/// `refs/remotes/origin/feature/x`, `x` for a local upstream.
fn remote_branch(upstream: Option<&str>) -> Option<String> {
    let upstream = upstream?;
    upstream
        .strip_prefix("refs/remotes/")
        .and_then(|rest| rest.split_once('/'))
        .map(|(_, branch)| branch)
        .or_else(|| upstream.strip_prefix("refs/heads/"))
        .map(str::to_string)
}

/// The remote a tracking ref belongs to: `origin` for
/// `refs/remotes/origin/main`; `None` for anything else.
pub fn remote_of(upstream: Option<&str>) -> Option<String> {
    let tracking = upstream?.strip_prefix("refs/remotes/")?;
    let (remote, branch) = tracking.split_once('/')?;
    (!remote.is_empty() && !branch.is_empty()).then(|| remote.to_string())
}

/// The local branches the push dialog lists, from the refs as Git lists them:
/// the current branch first, then the others as they come; `only` narrows it
/// to one branch. Each goes to its upstream's branch, or to the same name
/// without one, and carries the commit a lease would name.
pub fn candidates(refs: &Refs, only: Option<&str>) -> Vec<PushCandidate> {
    let mut states: Vec<&BranchState> = refs
        .upstreams
        .iter()
        .filter(|state| only.is_none_or(|only| only == state.name))
        .collect();
    states.sort_by_key(|state| refs.branch.as_deref() != Some(state.name.as_str()));
    states
        .into_iter()
        .map(|state| {
            let remote_oid = state.upstream.as_deref().and_then(|upstream| {
                refs.branches
                    .iter()
                    .find(|branch| branch.full_ref == upstream)
                    .map(|branch| branch.head.clone())
            });
            PushCandidate::new(
                &state.name,
                state.upstream.as_deref(),
                state.track,
                remote_oid,
            )
        })
        .collect()
}

/// One row of the push dialog: a candidate as the plan or the result speaks
/// of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRow {
    /// The local name, `main` or `v1`.
    pub name: String,
    /// The remote branch or tag, as the remote knows it.
    pub to: String,
    /// Whether the row is picked.
    pub selected: bool,
    /// The ahead/behind label, `↑2 ↓1`; `None` when there is nothing to say.
    pub counts: Option<String>,
    /// What Git says it would do, or did; `None` until Git answered.
    pub outcome: Option<PushOutcome>,
    /// The abbreviated ids Git printed with a fast-forward or a forced update.
    pub range: Option<String>,
}

#[cfg(test)]
impl PushRow {
    /// The row in words: `main → origin/main`, then what Git says of it. The
    /// dialog paints these pieces each in its own colour; the tests check the
    /// pieces against this line.
    pub fn line(&self, remote: &str) -> String {
        let mut line = format!("{} \u{2192} {}/{}", self.name, remote, self.to);
        if let Some(counts) = &self.counts {
            line.push_str(&format!("  {counts}"));
        }
        if let Some(outcome) = &self.outcome {
            line.push_str(&format!("  {}", outcome_text(outcome)));
            if let Some(range) = &self.range {
                line.push_str(&format!(" {range}"));
            }
        } else {
            line.push_str("  asking Git\u{2026}");
        }
        line
    }
}

/// What Git says of one ref, in a few words.
pub fn outcome_text(outcome: &PushOutcome) -> String {
    match outcome {
        PushOutcome::New => "new branch".to_string(),
        PushOutcome::FastForward => "fast-forward".to_string(),
        PushOutcome::Forced => "forced update, protected by the lease".to_string(),
        PushOutcome::Deleted => "deleted".to_string(),
        PushOutcome::UpToDate => "up to date".to_string(),
        PushOutcome::Rejected { status, reason } => match reason {
            Some(reason) => format!("rejected ({reason})"),
            None => format!("rejected ({status})"),
        },
    }
}

/// What a push result asks the user to do, by what Git refused; `None` when
/// nothing was refused.
pub fn refusal_hint(report: &PushReport) -> Option<String> {
    let stale = report.updates.iter().any(|update| {
        matches!(
            &update.outcome,
            PushOutcome::Rejected {
                reason: Some(reason),
                ..
            } if reason == "stale info"
        )
    });
    if stale {
        return Some(
            "The remote changed since the plan was made, so nothing was rewritten. Fetch and review the remote commits, then push again."
                .to_string(),
        );
    }
    report
        .updates
        .iter()
        .any(|update| update.outcome.needs_lease())
        .then(|| {
            "Fetch and review the remote commits first; a push that rewrites them needs the protection ticked, and names the commit the remote has to be at."
                .to_string()
        })
}

/// The push dialog: the branches and tags to push to one remote, Git's plan
/// for them, and the options that travel with the push.
#[derive(Clone, Debug, PartialEq)]
pub struct PushDraft {
    pub remote: String,
    pub candidates: Vec<PushCandidate>,
    /// Tags picked before the dialog opened, from a tag's menu.
    pub tags: Vec<String>,
    /// Git's dry run of the current selection; `None` until it answered.
    pub plan: Option<PushReport>,
    /// Every ref moves or none does.
    pub atomic: bool,
    /// Annotated tags reachable from the branches pushed go along.
    pub follow_tags: bool,
    /// Push the rows Git would reject, each with a lease naming the commit the
    /// remote was at when the plan was shown.
    pub protected: bool,
    pub phase: SyncPhase,
    /// Why Git refused the plan or the push, in its words.
    pub error: Option<String>,
    /// The push that ran, for the result rows.
    pub result: Option<PushReport>,
    /// The remote changed since the plan was made: fetch before asking again,
    /// so the rows speak of the remote as it is now.
    pub again: bool,
    /// Counts the plans asked for; an answer to an earlier one is dropped.
    generation: u64,
}

impl PushDraft {
    /// The dialog before Git answered: the candidates as listed, the tags
    /// picked, the options off.
    pub fn new(remote: String, candidates: Vec<PushCandidate>, tags: Vec<String>) -> Self {
        Self {
            remote,
            candidates,
            tags,
            plan: None,
            atomic: false,
            follow_tags: false,
            protected: false,
            phase: SyncPhase::Planning,
            error: None,
            result: None,
            again: false,
            generation: 0,
        }
    }

    pub fn title(&self) -> String {
        format!("Push to {}", self.remote)
    }

    /// The remote refused the plan or the push as stale: fetch first, then ask
    /// again. `false` unless a result is on screen.
    pub fn refetch(&mut self) -> bool {
        if self.phase != SyncPhase::Done {
            return false;
        }
        self.result = None;
        self.error = None;
        self.protected = false;
        self.again = true;
        self.replan();
        true
    }

    /// Whether the dialog takes changes: only while the plan is on screen.
    fn editable(&self) -> bool {
        self.phase == SyncPhase::Ready
    }

    /// What Git is asked to push: the picked branches, then the tags.
    pub fn targets(&self) -> Vec<PushTarget> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.selected)
            .map(PushCandidate::target)
            .chain(self.tags.iter().cloned().map(PushTarget::Tag))
            .collect()
    }

    /// How the push runs; the leases are only those of the picked rows Git
    /// would reject, and only while the protection is ticked.
    pub fn options(&self) -> PushOptions {
        PushOptions {
            atomic: self.atomic,
            follow_tags: self.follow_tags,
            leases: if self.protected {
                self.plan
                    .as_ref()
                    .map(|plan| {
                        plan.updates
                            .iter()
                            .filter(|update| update.outcome.needs_lease())
                            .filter_map(|update| {
                                self.candidates
                                    .iter()
                                    .find(|candidate| {
                                        candidate.selected
                                            && update.reference
                                                == format!("refs/heads/{}", candidate.to)
                                    })
                                    .and_then(PushCandidate::lease)
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            },
        }
    }

    /// The rows as the dialog lists them: every candidate, picked or not, with
    /// what the plan says of it; then the tags.
    pub fn rows(&self) -> Vec<PushRow> {
        let plan = self.plan.as_ref();
        self.candidates
            .iter()
            .map(|candidate| {
                let update = plan.and_then(|plan| {
                    plan.updates
                        .iter()
                        .find(|update| update.reference == format!("refs/heads/{}", candidate.to))
                });
                PushRow {
                    name: candidate.name.clone(),
                    to: candidate.to.clone(),
                    selected: candidate.selected,
                    counts: counts_text(candidate.track),
                    outcome: update.map(|update| update.outcome.clone()),
                    range: update.and_then(range_text),
                }
            })
            .chain(self.tags.iter().map(|tag| {
                let update = plan.and_then(|plan| {
                    plan.updates
                        .iter()
                        .find(|update| update.reference == format!("refs/tags/{tag}"))
                });
                PushRow {
                    name: tag.clone(),
                    to: tag.clone(),
                    selected: true,
                    counts: None,
                    outcome: update.map(|update| update.outcome.clone()),
                    range: update.and_then(range_text),
                }
            }))
            .collect()
    }

    /// The result rows: what the push did to each ref, in Git's order.
    pub fn result_rows(&self) -> Vec<PushRow> {
        self.result
            .as_ref()
            .map(|result| {
                result
                    .updates
                    .iter()
                    .map(|update| PushRow {
                        name: update
                            .source
                            .as_deref()
                            .map(|source| {
                                source
                                    .strip_prefix("refs/heads/")
                                    .or_else(|| source.strip_prefix("refs/tags/"))
                                    .unwrap_or(source)
                                    .to_string()
                            })
                            .unwrap_or_default(),
                        to: update.name().to_string(),
                        selected: true,
                        counts: None,
                        outcome: Some(update.outcome.clone()),
                        range: range_text(update),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The lines Git printed besides the per-ref summary: hints, the remote's
    /// own messages.
    pub fn notes(&self) -> Vec<String> {
        let plan = self.result.as_ref().or(self.plan.as_ref());
        plan.map(|plan| plan.notes.clone()).unwrap_or_default()
    }

    /// Whether some picked row would rewrite the remote, which only the
    /// protection allows.
    pub fn needs_lease(&self) -> bool {
        self.plan.as_ref().is_some_and(PushReport::needs_lease)
    }

    /// The leases the protection would send, in words: one line per row that
    /// needs one, naming the commit the remote has to be at.
    pub fn lease_lines(&self) -> Vec<String> {
        let Some(plan) = &self.plan else {
            return Vec::new();
        };
        plan.updates
            .iter()
            .filter(|update| update.outcome.needs_lease())
            .filter_map(|update| {
                let candidate = self.candidates.iter().find(|candidate| {
                    candidate.selected && update.reference == format!("refs/heads/{}", candidate.to)
                })?;
                let lease = candidate.lease()?;
                Some(format!(
                    "{}: the remote must still be at {}",
                    candidate.to,
                    lease.expected.short()
                ))
            })
            .collect()
    }

    /// Picks or unpicks a row; the plan is asked again. `false` while the
    /// dialog is not taking changes or the index is out of range.
    pub fn toggle_row(&mut self, index: usize) -> bool {
        if !self.editable() {
            return false;
        }
        let Some(candidate) = self.candidates.get_mut(index) else {
            return false;
        };
        candidate.selected = !candidate.selected;
        self.protected = false;
        self.replan();
        true
    }

    /// Ticks or unticks the atomic option; the plan is asked again, since an
    /// atomic push reports a refusal differently.
    pub fn toggle_atomic(&mut self) -> bool {
        if !self.editable() {
            return false;
        }
        self.atomic = !self.atomic;
        self.protected = false;
        self.replan();
        true
    }

    /// Ticks or unticks following tags; the plan is asked again, since the
    /// tags it brings are rows of their own.
    pub fn toggle_follow_tags(&mut self) -> bool {
        if !self.editable() {
            return false;
        }
        self.follow_tags = !self.follow_tags;
        self.protected = false;
        self.replan();
        true
    }

    /// Ticks or unticks the protection of the rows that need a lease; a plan
    /// that needs none leaves it unticked and answers `false`.
    pub fn toggle_protected(&mut self) -> bool {
        if !self.editable() || !self.needs_lease() {
            return false;
        }
        self.protected = !self.protected;
        true
    }

    /// Forgets the plan: the dialog asks Git again before anything is pushed,
    /// and answers to the plan before are no longer wanted. The number the
    /// answer has to name is returned.
    pub(crate) fn replan(&mut self) -> u64 {
        self.plan = None;
        self.error = None;
        self.phase = SyncPhase::Planning;
        self.generation += 1;
        self.generation
    }

    /// The plan being waited for; [`Self::apply_plan`] takes it back.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Git's answer to the dry run of plan `generation`: the plan goes on
    /// screen, and a refusal of the plan itself is its words with nothing to
    /// push. An answer to a plan the user changed since is dropped.
    pub fn apply_plan(&mut self, generation: u64, result: Result<PushReport, String>) -> bool {
        if self.phase != SyncPhase::Planning || generation != self.generation {
            return false;
        }
        self.phase = SyncPhase::Ready;
        self.again = false;
        match result {
            Ok(report) => {
                self.plan = Some(report);
                self.error = None;
            }
            Err(error) => {
                self.plan = None;
                self.error = Some(error);
            }
        }
        true
    }

    /// Why the Push button is greyed, when it is.
    pub fn blocked_reason(&self) -> Option<String> {
        match self.phase {
            SyncPhase::Planning => Some(if self.again {
                "Fetching the remote, then asking Git what the push would do\u{2026}".to_string()
            } else {
                "Asking Git what the push would do\u{2026}".to_string()
            }),
            SyncPhase::Running(_) | SyncPhase::Done => None,
            SyncPhase::Ready => {
                if let Some(error) = &self.error {
                    return Some(error.clone());
                }
                let plan = self.plan.as_ref()?;
                if self.targets().is_empty() {
                    return Some("Pick a branch or a tag to push.".to_string());
                }
                if self.needs_lease() && !self.protected {
                    return Some(
                        "A picked branch would rewrite the remote; tick the protection to push it anyway."
                            .to_string(),
                    );
                }
                let nothing = plan
                    .updates
                    .iter()
                    .filter(|update| update.outcome != PushOutcome::UpToDate)
                    .count()
                    == 0;
                nothing.then(|| format!("Everything picked is already on {}.", self.remote))
            }
        }
    }

    /// Whether the Push button takes a click.
    pub fn can_push(&self) -> bool {
        self.phase == SyncPhase::Ready && self.blocked_reason().is_none()
    }

    /// The push starts as activity `id`: the dialog shows it running and
    /// takes no change until Git answered.
    pub fn begin(&mut self, id: ActivityId) -> bool {
        if !self.can_push() {
            return false;
        }
        self.phase = SyncPhase::Running(id);
        true
    }

    /// Git's answer to the push, or why it did not happen; an answer to a
    /// push that is not the one running is dropped.
    pub fn finish(&mut self, result: Result<PushReport, String>) -> bool {
        if !matches!(self.phase, SyncPhase::Running(_)) {
            return false;
        }
        self.phase = SyncPhase::Done;
        match result {
            Ok(report) => {
                self.result = Some(report);
                self.error = None;
            }
            Err(error) => {
                self.result = None;
                self.error = Some(error);
            }
        }
        true
    }

    /// What the push did, in a sentence for the status bar.
    pub fn result_summary(&self) -> String {
        let Some(result) = &self.result else {
            return String::new();
        };
        let moved = result.moved();
        let rejected = result.rejected();
        let names: Vec<String> = result
            .updates
            .iter()
            .filter(|update| update.outcome.moved())
            .map(|update| update.name().to_string())
            .collect();
        match (moved, rejected) {
            (0, 0) => "Nothing to push; everything is up to date.".to_string(),
            (0, _) => format!("Nothing was pushed; {rejected} rejected."),
            (_, 0) => format!("Pushed {} to {}.", join(&names), self.remote),
            (moved, rejected) => format!(
                "Pushed {moved} of {} to {}; {rejected} rejected.",
                moved + rejected,
                self.remote
            ),
        }
    }

    /// Whether the push refused something, so the result stays on screen with
    /// the way out.
    pub fn refused(&self) -> bool {
        self.result
            .as_ref()
            .is_some_and(|result| result.rejected() > 0)
            || self.error.is_some()
    }

    /// What a refused plan or result asks the user to do, in a sentence;
    /// `None` when nothing on screen was refused.
    pub fn refusal_hint(&self) -> Option<String> {
        self.result
            .as_ref()
            .or(self.plan.as_ref())
            .and_then(refusal_hint)
    }
}

/// The abbreviated ids Git printed with a fast-forward or a forced update.
fn range_text(update: &PushUpdate) -> Option<String> {
    let from = update.from.as_deref()?;
    let to = update.to.as_deref()?;
    Some(match update.outcome {
        PushOutcome::Forced => format!("{from}...{to}"),
        _ => format!("{from}..{to}"),
    })
}

/// `a`, `a and b`, `a, b, c`.
fn join(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [head, rest @ ..] => {
            let mut text = head.clone();
            for name in rest {
                text.push_str(&format!(", {name}"));
            }
            text
        }
    }
}

/// What the Pull button shows of `track`: `↓2` when the branch is behind,
/// nothing else.
pub fn behind_text(track: Track) -> Option<String> {
    match track {
        Track::Behind(behind) => Some(behind),
        Track::Diverged { behind, .. } => Some(behind),
        Track::None | Track::UpToDate | Track::Ahead(_) | Track::Gone => None,
    }
    .map(|behind| format!("\u{2193}{behind}"))
}

/// What the Push button shows of `track`: `↑1` when there is something to
/// push, nothing else.
pub fn ahead_text(track: Track) -> Option<String> {
    match track {
        Track::Ahead(ahead) => Some(ahead),
        Track::Diverged { ahead, .. } => Some(ahead),
        Track::None | Track::UpToDate | Track::Behind(_) | Track::Gone => None,
    }
    .map(|ahead| format!("\u{2191}{ahead}"))
}

/// The counts of a branch against its upstream as one short label, `↑2 ↓1`;
/// nothing when there is nothing to push or pull.
pub fn counts_text(track: Track) -> Option<String> {
    let (ahead, behind) = match track {
        Track::Ahead(ahead) => (ahead, 0),
        Track::Behind(behind) => (0, behind),
        Track::Diverged { ahead, behind } => (ahead, behind),
        Track::None | Track::UpToDate | Track::Gone => return None,
    };
    let mut text = String::new();
    if ahead > 0 {
        text.push_str(&format!("\u{2191}{ahead}"));
    }
    if behind > 0 {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!("\u{2193}{behind}"));
    }
    Some(text)
}

/// The pull dialog: the strategy and the autostash of one pull of the current
/// branch, and what Git did.
#[derive(Clone, Debug, PartialEq)]
pub struct PullDraft {
    /// The current branch, short.
    pub branch: String,
    /// What it tracks, as the person knows it: `origin/main`.
    pub upstream: String,
    pub strategy: PullStrategy,
    pub autostash: bool,
    /// Tracked paths with changes, staged or not; what a pull may be blocked
    /// by and what an autostash would put away.
    pub changes: usize,
    pub phase: SyncPhase,
    pub error: Option<String>,
    pub report: Option<PullReport>,
}

impl PullDraft {
    /// The dialog as it opens: the strategy the user picked last time, the
    /// autostash off.
    pub fn new(branch: String, upstream: String, strategy: PullStrategy, changes: usize) -> Self {
        Self {
            branch,
            upstream,
            strategy,
            autostash: false,
            changes,
            phase: SyncPhase::Ready,
            error: None,
            report: None,
        }
    }

    pub fn title(&self) -> String {
        format!("Pull {} into {}", self.upstream, self.branch)
    }

    pub fn options(&self) -> PullOptions {
        PullOptions {
            strategy: self.strategy,
            autostash: self.autostash,
        }
    }

    /// What the strategy does, in one sentence.
    pub fn strategy_text(&self) -> String {
        match self.strategy {
            PullStrategy::Merge => format!(
                "Merges {} into {}; a merge commit is made when the branches diverged.",
                self.upstream, self.branch
            ),
            PullStrategy::Rebase => format!(
                "Rebases the commits of {} onto {}; a branch that is only behind fast-forwards.",
                self.branch, self.upstream
            ),
            PullStrategy::FastForwardOnly => format!(
                "Fast-forwards {} to {}; nothing happens when the branches diverged.",
                self.branch, self.upstream
            ),
        }
    }

    /// What happens to the local changes, in one sentence.
    pub fn changes_text(&self) -> String {
        let changes = format!(
            "{} local change{}",
            self.changes,
            if self.changes == 1 { "" } else { "s" }
        );
        if self.changes == 0 {
            return "No local changes to put away.".to_string();
        }
        if self.autostash {
            format!("The {changes} are stashed first and put back afterwards.")
        } else {
            format!(
                "The {changes} may be in the way of the pull; tick Autostash to stash them first."
            )
        }
    }

    /// Picks another strategy; `false` once the pull runs.
    pub fn set_strategy(&mut self, strategy: PullStrategy) -> bool {
        if self.phase != SyncPhase::Ready {
            return false;
        }
        self.strategy = strategy;
        true
    }

    /// Ticks or unticks the autostash; `false` once the pull runs.
    pub fn toggle_autostash(&mut self) -> bool {
        if self.phase != SyncPhase::Ready {
            return false;
        }
        self.autostash = !self.autostash;
        true
    }

    /// Whether the Pull button takes a click.
    pub fn can_pull(&self) -> bool {
        self.phase == SyncPhase::Ready
    }

    /// The pull starts as activity `id`.
    pub fn begin(&mut self, id: ActivityId) -> bool {
        if !self.can_pull() {
            return false;
        }
        self.phase = SyncPhase::Running(id);
        true
    }

    /// Git's answer to the pull, or why it did not happen; an answer to a
    /// pull that is not the one running is dropped.
    pub fn finish(&mut self, result: Result<PullReport, String>) -> bool {
        if !matches!(self.phase, SyncPhase::Running(_)) {
            return false;
        }
        self.phase = SyncPhase::Done;
        match result {
            Ok(report) => {
                self.report = Some(report);
                self.error = None;
            }
            Err(error) => {
                self.report = None;
                self.error = Some(error);
            }
        }
        true
    }

    /// The result in words: what the pull did, then what became of the
    /// stashed changes.
    pub fn result_lines(&self) -> Vec<String> {
        let Some(report) = &self.report else {
            return Vec::new();
        };
        let mut lines = vec![outcome_line(report, &self.branch, &self.upstream)];
        match report.autostash {
            Autostash::NotNeeded => {}
            Autostash::Applied => lines.push(
                "The stashed changes are back in the working tree.".to_string(),
            ),
            Autostash::Conflict => lines.push(
                "The stashed changes could not be put back; the entry stays in the stash list."
                    .to_string(),
            ),
            Autostash::Kept => lines.push(
                "Git keeps the stashed changes until the merge or the rebase is finished or aborted."
                    .to_string(),
            ),
        }
        lines
    }

    /// Whether Git stopped on a conflict: the operation strip takes over.
    pub fn stopped(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|report| report.outcome == PullOutcome::Conflict)
    }
}

/// What a pull did to the branch, in one sentence.
fn outcome_line(report: &PullReport, branch: &str, upstream: &str) -> String {
    match &report.outcome {
        PullOutcome::AlreadyUpToDate => format!("{branch} is already up to date with {upstream}."),
        PullOutcome::FastForward { from, to } => match from {
            Some(from) => format!(
                "Fast-forwarded {branch} from {} to {}.",
                from.short(),
                to.short()
            ),
            None => format!("Fast-forwarded {branch} to {}.", to.short()),
        },
        PullOutcome::Merged => format!("Merged {upstream} into {branch}."),
        PullOutcome::Rebased => format!("Rebased {branch} onto {upstream}."),
        PullOutcome::Conflict => "The pull stopped on a conflict; resolve the files, then finish or abort the merge or rebase.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::{Branch, BranchKind, BranchName};

    fn oid(character: u8) -> CommitHash {
        CommitHash(vec![character; 40].into_iter().map(char::from).collect())
    }

    fn candidate(
        name: &str,
        upstream: Option<&str>,
        track: Track,
        remote_oid: Option<u8>,
    ) -> PushCandidate {
        PushCandidate::new(name, upstream, track, remote_oid.map(oid))
    }

    fn update(reference: &str, outcome: PushOutcome) -> PushUpdate {
        PushUpdate {
            source: Some(reference.to_string()),
            reference: reference.to_string(),
            outcome,
            from: None,
            to: None,
        }
    }

    fn plan_of(
        draft: &PushDraft,
        outcomes: Vec<(&str, PushOutcome)>,
    ) -> Result<PushReport, String> {
        Ok(PushReport {
            remote: draft.remote.clone(),
            url: String::new(),
            updates: outcomes
                .into_iter()
                .map(|(reference, outcome)| update(reference, outcome))
                .collect(),
            notes: Vec::new(),
        })
    }

    fn ready(draft: &mut PushDraft, outcomes: Vec<(&str, PushOutcome)>) {
        let generation = draft.replan();
        let plan = plan_of(draft, outcomes);
        assert!(draft.apply_plan(generation, plan));
    }

    #[test]
    fn a_branch_is_picked_when_there_is_something_to_push_and_goes_to_its_upstream() {
        let ahead = candidate(
            "feature/x",
            Some("refs/remotes/origin/feature/x"),
            Track::Ahead(2),
            Some(b'a'),
        );
        assert_eq!(ahead.to, "feature/x");
        assert!(ahead.selected);
        assert_eq!(
            ahead.target(),
            PushTarget::Branch {
                name: "feature/x".to_string(),
                to: None
            }
        );
        assert_eq!(
            ahead.lease(),
            Some(Lease {
                reference: "refs/heads/feature/x".to_string(),
                expected: oid(b'a')
            })
        );

        let behind = candidate(
            "main",
            Some("refs/remotes/origin/main"),
            Track::Behind(3),
            Some(b'b'),
        );
        assert!(!behind.selected);
        let same = candidate(
            "main",
            Some("refs/remotes/origin/main"),
            Track::UpToDate,
            Some(b'b'),
        );
        assert!(!same.selected);

        // No upstream: the same name on the remote, picked, and no lease.
        let fresh = candidate("wip", None, Track::None, None);
        assert!(fresh.selected);
        assert_eq!(fresh.to, "wip");
        assert_eq!(fresh.lease(), None);

        // A local upstream names its branch too.
        let local = candidate("x", Some("refs/heads/y"), Track::Ahead(1), None);
        assert_eq!(local.to, "y");
        assert_eq!(
            local.target(),
            PushTarget::Branch {
                name: "x".to_string(),
                to: Some("y".to_string())
            }
        );
    }

    #[test]
    fn the_rows_carry_the_counts_and_what_git_says() {
        let mut draft = PushDraft::new(
            "origin".to_string(),
            vec![
                candidate(
                    "main",
                    Some("refs/remotes/origin/main"),
                    Track::Diverged {
                        ahead: 2,
                        behind: 1,
                    },
                    Some(b'a'),
                ),
                candidate(
                    "feature",
                    Some("refs/remotes/origin/feature"),
                    Track::Ahead(1),
                    Some(b'b'),
                ),
                candidate("wip", None, Track::None, None),
            ],
            vec!["v1".to_string()],
        );
        let rows = draft.rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].counts.as_deref(), Some("\u{2191}2 \u{2193}1"));
        assert_eq!(rows[1].counts.as_deref(), Some("\u{2191}1"));
        assert_eq!((rows[2].counts.clone(), rows[2].selected), (None, true));
        assert_eq!((rows[3].name.as_str(), rows[3].to.as_str()), ("v1", "v1"));
        assert!(rows.iter().all(|row| row.outcome.is_none()));
        assert!(rows[0].line("origin").ends_with("asking Git\u{2026}"));

        ready(
            &mut draft,
            vec![
                (
                    "refs/heads/main",
                    PushOutcome::Rejected {
                        status: "rejected".to_string(),
                        reason: Some("non-fast-forward".to_string()),
                    },
                ),
                ("refs/heads/feature", PushOutcome::FastForward),
                ("refs/heads/wip", PushOutcome::New),
                ("refs/tags/v1", PushOutcome::UpToDate),
            ],
        );
        let rows = draft.rows();
        assert_eq!(
            rows[0].line("origin"),
            "main \u{2192} origin/main  \u{2191}2 \u{2193}1  rejected (non-fast-forward)"
        );
        assert_eq!(
            rows[1].line("origin"),
            "feature \u{2192} origin/feature  \u{2191}1  fast-forward"
        );
        assert_eq!(
            rows[2].line("origin"),
            "wip \u{2192} origin/wip  new branch"
        );
        assert_eq!(rows[3].line("origin"), "v1 \u{2192} origin/v1  up to date");
    }

    #[test]
    fn a_rejected_row_needs_the_protection_and_the_lease_names_the_tracking_commit() {
        let mut draft = PushDraft::new(
            "origin".to_string(),
            vec![
                candidate(
                    "main",
                    Some("refs/remotes/origin/main"),
                    Track::Diverged {
                        ahead: 1,
                        behind: 1,
                    },
                    Some(b'a'),
                ),
                candidate(
                    "feature",
                    Some("refs/remotes/origin/feature"),
                    Track::Ahead(1),
                    Some(b'b'),
                ),
            ],
            Vec::new(),
        );
        assert!(!draft.can_push());
        assert_eq!(
            draft.blocked_reason().as_deref(),
            Some("Asking Git what the push would do\u{2026}")
        );
        ready(
            &mut draft,
            vec![
                (
                    "refs/heads/main",
                    PushOutcome::Rejected {
                        status: "rejected".to_string(),
                        reason: Some("non-fast-forward".to_string()),
                    },
                ),
                ("refs/heads/feature", PushOutcome::FastForward),
            ],
        );
        assert!(draft.needs_lease());
        assert!(!draft.protected);
        assert!(!draft.can_push());
        assert_eq!(
            draft.blocked_reason().as_deref(),
            Some(
                "A picked branch would rewrite the remote; tick the protection to push it anyway."
            )
        );
        assert!(draft.options().leases.is_empty());
        assert_eq!(
            draft.lease_lines(),
            vec!["main: the remote must still be at aaaaaaaa".to_string()]
        );

        assert!(draft.toggle_protected());
        assert!(draft.protected);
        assert!(draft.can_push());
        assert_eq!(
            draft.options().leases,
            vec![Lease {
                reference: "refs/heads/main".to_string(),
                expected: oid(b'a')
            }]
        );
        // Ticking it again puts the push back to refused.
        assert!(draft.toggle_protected());
        assert!(!draft.can_push());

        // Unpicking the rejected row is the other way out, and asks again.
        assert!(draft.toggle_row(0));
        assert_eq!(draft.phase, SyncPhase::Planning);
        assert!(!draft.can_push());
        ready(
            &mut draft,
            vec![("refs/heads/feature", PushOutcome::FastForward)],
        );
        assert!(!draft.needs_lease());
        assert!(draft.can_push());
        assert!(draft.options().leases.is_empty());
        assert!(!draft.toggle_protected());
    }

    #[test]
    fn a_new_plan_drops_the_protection_and_a_stale_answer_is_ignored() {
        let mut draft = PushDraft::new(
            "origin".to_string(),
            vec![candidate(
                "main",
                Some("refs/remotes/origin/main"),
                Track::Diverged {
                    ahead: 1,
                    behind: 1,
                },
                Some(b'a'),
            )],
            Vec::new(),
        );
        let rejected = vec![(
            "refs/heads/main",
            PushOutcome::Rejected {
                status: "rejected".to_string(),
                reason: Some("non-fast-forward".to_string()),
            },
        )];
        ready(&mut draft, rejected.clone());
        assert!(draft.toggle_protected());
        // A changed option asks Git again, and the protection is not carried.
        let stale = draft.generation();
        assert!(draft.toggle_atomic());
        assert!(draft.atomic);
        assert!(!draft.protected);
        assert_eq!(draft.phase, SyncPhase::Planning);
        assert_eq!(draft.generation(), stale + 1);
        // The answer to the plan asked before the change is dropped, and so
        // is one to no plan at all.
        assert!(!draft.apply_plan(
            stale,
            plan_of(&draft, vec![("refs/heads/main", PushOutcome::FastForward)])
        ));
        assert!(!draft.apply_plan(draft.generation() + 5, plan_of(&draft, Vec::new())));
        assert_eq!(draft.phase, SyncPhase::Planning);
        assert!(draft.apply_plan(draft.generation(), plan_of(&draft, rejected)));
        assert!(!draft.protected);
        assert!(!draft.can_push());
        // Nothing picked is refused its own way.
        assert!(draft.toggle_row(0));
        assert!(draft.apply_plan(draft.generation(), plan_of(&draft, Vec::new())));
        assert_eq!(
            draft.blocked_reason().as_deref(),
            Some("Pick a branch or a tag to push.")
        );
        // An index out of range changes nothing.
        assert!(!draft.toggle_row(7));
    }

    #[test]
    fn a_refused_plan_and_a_refused_push_are_shown_in_gits_words() {
        let mut draft = PushDraft::new(
            "origin".to_string(),
            vec![candidate(
                "main",
                Some("refs/remotes/origin/main"),
                Track::Ahead(1),
                Some(b'a'),
            )],
            Vec::new(),
        );
        assert!(draft.apply_plan(
            draft.generation(),
            Err("No remote named origin.".to_string())
        ));
        assert_eq!(draft.phase, SyncPhase::Ready);
        assert_eq!(
            draft.blocked_reason().as_deref(),
            Some("No remote named origin.")
        );
        assert!(!draft.begin(3));
        assert!(!draft.finish(Ok(PushReport {
            remote: "origin".to_string(),
            url: String::new(),
            updates: Vec::new(),
            notes: Vec::new()
        })));

        ready(&mut draft, vec![("refs/heads/main", PushOutcome::UpToDate)]);
        assert_eq!(
            draft.blocked_reason().as_deref(),
            Some("Everything picked is already on origin.")
        );
        assert!(!draft.can_push());
        // Follow tags is an option like any other; the plan is asked again.
        assert!(draft.toggle_follow_tags());
        assert!(draft.follow_tags);
        ready(
            &mut draft,
            vec![
                ("refs/heads/main", PushOutcome::FastForward),
                ("refs/tags/v1", PushOutcome::New),
            ],
        );
        assert!(draft.can_push());
        assert!(draft.begin(4));
        assert_eq!(draft.phase, SyncPhase::Running(4));
        assert!(!draft.toggle_atomic());
        assert!(!draft.toggle_row(0));
        assert!(draft.finish(Err("fatal: could not read from remote.".to_string())));
        assert_eq!(draft.phase, SyncPhase::Done);
        assert_eq!(
            draft.error.as_deref(),
            Some("fatal: could not read from remote.")
        );
        assert!(draft.refused());
        assert!(draft.result_rows().is_empty());
        assert!(!draft.finish(Ok(PushReport {
            remote: "origin".to_string(),
            url: String::new(),
            updates: Vec::new(),
            notes: Vec::new()
        })));
    }

    fn result(updates: Vec<PushUpdate>) -> PushReport {
        PushReport {
            remote: "origin".to_string(),
            url: String::new(),
            updates,
            notes: vec!["remote: hello".to_string()],
        }
    }

    fn report(outcome: PullOutcome, autostash: Autostash) -> PullReport {
        PullReport {
            upstream: "origin/main".to_string(),
            outcome,
            autostash,
            notes: Vec::new(),
        }
    }

    #[test]
    fn a_partial_push_says_what_went_and_what_stayed() {
        let mut draft = PushDraft::new(
            "origin".to_string(),
            vec![candidate(
                "main",
                Some("refs/remotes/origin/main"),
                Track::Ahead(1),
                Some(b'a'),
            )],
            Vec::new(),
        );
        ready(
            &mut draft,
            vec![("refs/heads/main", PushOutcome::FastForward)],
        );
        assert!(draft.begin(1));
        let report = result(vec![
            PushUpdate {
                source: Some("refs/heads/main".to_string()),
                reference: "refs/heads/main".to_string(),
                outcome: PushOutcome::FastForward,
                from: Some("a1b2c3d".to_string()),
                to: Some("d4e5f6a".to_string()),
            },
            PushUpdate {
                source: Some("refs/heads/feature".to_string()),
                reference: "refs/heads/feature".to_string(),
                outcome: PushOutcome::Rejected {
                    status: "rejected".to_string(),
                    reason: Some("stale info".to_string()),
                },
                from: None,
                to: None,
            },
            PushUpdate {
                source: Some("refs/heads/old".to_string()),
                reference: "refs/heads/old".to_string(),
                outcome: PushOutcome::Forced,
                from: Some("a1b2c3d".to_string()),
                to: Some("d4e5f6a".to_string()),
            },
        ]);
        assert!(draft.finish(Ok(report)));
        assert_eq!(draft.phase, SyncPhase::Done);
        assert!(draft.refused());
        let rows = draft.result_rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0].line("origin"),
            "main \u{2192} origin/main  fast-forward a1b2c3d..d4e5f6a"
        );
        assert_eq!(
            rows[1].line("origin"),
            "feature \u{2192} origin/feature  rejected (stale info)"
        );
        assert_eq!(
            rows[2].line("origin"),
            "old \u{2192} origin/old  forced update, protected by the lease a1b2c3d...d4e5f6a"
        );
        assert_eq!(
            draft.result_summary(),
            "Pushed 2 of 3 to origin; 1 rejected."
        );
        assert_eq!(draft.notes(), vec!["remote: hello".to_string()]);
        assert!(
            draft
                .refusal_hint()
                .unwrap()
                .starts_with("The remote changed since the plan was made")
        );

        // Nothing moved: the sentences say so, and name the refused count.
        let mut draft = PushDraft::new("origin".to_string(), Vec::new(), Vec::new());
        draft.phase = SyncPhase::Running(2);
        assert!(draft.finish(Ok(result(vec![update(
            "refs/heads/main",
            PushOutcome::UpToDate
        )]))));
        assert_eq!(
            draft.result_summary(),
            "Nothing to push; everything is up to date."
        );
        assert!(!draft.refused());
        let mut draft = PushDraft::new("origin".to_string(), Vec::new(), Vec::new());
        draft.phase = SyncPhase::Running(2);
        assert!(draft.finish(Ok(result(vec![update(
            "refs/heads/main",
            PushOutcome::Rejected {
                status: "rejected".to_string(),
                reason: Some("non-fast-forward".to_string())
            },
        )]))));
        assert_eq!(draft.result_summary(), "Nothing was pushed; 1 rejected.");
        assert!(
            draft
                .refusal_hint()
                .unwrap()
                .starts_with("Fetch and review the remote commits first")
        );

        let mut draft = PushDraft::new("origin".to_string(), Vec::new(), Vec::new());
        draft.phase = SyncPhase::Running(2);
        assert!(draft.finish(Ok(result(vec![
            update("refs/heads/main", PushOutcome::New),
            update("refs/heads/x", PushOutcome::New)
        ]))));
        assert_eq!(draft.result_summary(), "Pushed main and x to origin.");
    }

    #[test]
    fn a_pull_names_its_strategy_and_its_local_changes() {
        let mut draft = PullDraft::new(
            "main".to_string(),
            "origin/main".to_string(),
            PullStrategy::Rebase,
            2,
        );
        assert_eq!(draft.title(), "Pull origin/main into main");
        assert_eq!(
            draft.strategy_text(),
            "Rebases the commits of main onto origin/main; a branch that is only behind fast-forwards."
        );
        assert_eq!(
            draft.changes_text(),
            "The 2 local changes may be in the way of the pull; tick Autostash to stash them first."
        );
        assert!(!draft.autostash);
        assert!(draft.toggle_autostash());
        assert_eq!(
            draft.changes_text(),
            "The 2 local changes are stashed first and put back afterwards."
        );
        assert_eq!(
            draft.options(),
            PullOptions {
                strategy: PullStrategy::Rebase,
                autostash: true
            }
        );
        assert!(draft.set_strategy(PullStrategy::FastForwardOnly));
        assert_eq!(
            draft.strategy_text(),
            "Fast-forwards main to origin/main; nothing happens when the branches diverged."
        );
        assert!(draft.set_strategy(PullStrategy::Merge));
        assert_eq!(
            draft.strategy_text(),
            "Merges origin/main into main; a merge commit is made when the branches diverged."
        );
        let clean = PullDraft::new(
            "main".to_string(),
            "origin/main".to_string(),
            PullStrategy::Merge,
            0,
        );
        assert_eq!(clean.changes_text(), "No local changes to put away.");
        assert!(draft.can_pull());
        assert!(draft.begin(9));
        assert_eq!(draft.phase, SyncPhase::Running(9));
        assert!(!draft.set_strategy(PullStrategy::Rebase));
        assert!(!draft.toggle_autostash());
        assert!(!draft.begin(10));
    }

    #[test]
    fn a_pull_result_says_what_happened_and_what_became_of_the_stash() {
        let report = |outcome: PullOutcome, autostash: Autostash| PullReport {
            upstream: "origin/main".to_string(),
            outcome,
            autostash,
            notes: Vec::new(),
        };
        let lines = |outcome: PullOutcome, autostash: Autostash| {
            let mut draft = PullDraft::new(
                "main".to_string(),
                "origin/main".to_string(),
                PullStrategy::Merge,
                0,
            );
            assert!(draft.begin(1));
            assert!(draft.finish(Ok(report(outcome, autostash))));
            assert_eq!(draft.phase, SyncPhase::Done);
            draft.result_lines()
        };
        assert_eq!(
            lines(PullOutcome::AlreadyUpToDate, Autostash::NotNeeded),
            vec!["main is already up to date with origin/main.".to_string()]
        );
        assert_eq!(
            lines(
                PullOutcome::FastForward {
                    from: Some(oid(b'a')),
                    to: oid(b'b')
                },
                Autostash::NotNeeded
            ),
            vec!["Fast-forwarded main from aaaaaaaa to bbbbbbbb.".to_string()]
        );
        assert_eq!(
            lines(
                PullOutcome::FastForward {
                    from: None,
                    to: oid(b'b')
                },
                Autostash::NotNeeded
            ),
            vec!["Fast-forwarded main to bbbbbbbb.".to_string()]
        );
        assert_eq!(
            lines(PullOutcome::Merged, Autostash::Applied),
            vec![
                "Merged origin/main into main.".to_string(),
                "The stashed changes are back in the working tree.".to_string(),
            ]
        );
        assert_eq!(
            lines(PullOutcome::Rebased, Autostash::Conflict),
            vec![
                "Rebased main onto origin/main.".to_string(),
                "The stashed changes could not be put back; the entry stays in the stash list."
                    .to_string(),
            ]
        );
        let stopped = lines(PullOutcome::Conflict, Autostash::Kept);
        assert_eq!(
            stopped,
            vec![
                "The pull stopped on a conflict; resolve the files, then finish or abort the merge or rebase.".to_string(),
                "Git keeps the stashed changes until the merge or the rebase is finished or aborted.".to_string(),
            ]
        );

        let mut draft = PullDraft::new(
            "main".to_string(),
            "origin/main".to_string(),
            PullStrategy::Merge,
            0,
        );
        assert!(draft.begin(1));
        assert!(draft.finish(Ok(report(PullOutcome::Conflict, Autostash::NotNeeded))));
        assert!(draft.stopped());
        assert_eq!(
            draft.result_lines()[0],
            "The pull stopped on a conflict; resolve the files, then finish or abort the merge or rebase."
        );
        assert!(!draft.finish(Err("late".to_string())));
    }

    #[test]
    fn a_refused_pull_keeps_its_words_and_takes_no_second_answer() {
        let mut draft = PullDraft::new(
            "main".to_string(),
            "origin/main".to_string(),
            PullStrategy::FastForwardOnly,
            0,
        );
        assert!(draft.begin(5));
        assert!(
            draft.finish(Err(
                "The branches diverged: a fast-forward is not possible; merge or rebase instead."
                    .to_string()
            ))
        );
        assert_eq!(draft.phase, SyncPhase::Done);
        assert_eq!(
            draft.error.as_deref(),
            Some("The branches diverged: a fast-forward is not possible; merge or rebase instead.")
        );
        assert!(draft.result_lines().is_empty());
        assert!(!draft.stopped());
        assert!(!draft.finish(Ok(report(PullOutcome::Merged, Autostash::NotNeeded))));
    }

    #[test]
    fn a_stale_result_fetches_before_the_next_plan() {
        let mut draft = PushDraft::new(
            "origin".to_string(),
            vec![candidate(
                "main",
                Some("refs/remotes/origin/main"),
                Track::Ahead(1),
                Some(b'a'),
            )],
            Vec::new(),
        );
        assert!(!draft.refetch(), "nothing ran yet");
        ready(
            &mut draft,
            vec![("refs/heads/main", PushOutcome::FastForward)],
        );
        assert!(draft.begin(1));
        assert!(draft.finish(Ok(result(vec![update(
            "refs/heads/main",
            PushOutcome::Rejected {
                status: "rejected".to_string(),
                reason: Some("stale info".to_string())
            },
        )]))));
        assert!(draft.refused());
        assert!(draft.refetch());
        assert_eq!(draft.phase, SyncPhase::Planning);
        assert!(draft.again);
        assert!(draft.result.is_none());
        assert_eq!(
            draft.blocked_reason().as_deref(),
            Some("Fetching the remote, then asking Git what the push would do\u{2026}")
        );
        assert!(!draft.refetch());
        ready(
            &mut draft,
            vec![("refs/heads/main", PushOutcome::FastForward)],
        );
        assert!(!draft.again);
        assert!(draft.can_push());
    }

    #[test]
    fn the_buttons_show_their_own_count() {
        assert_eq!(behind_text(Track::Behind(2)).as_deref(), Some("\u{2193}2"));
        assert_eq!(
            behind_text(Track::Diverged {
                ahead: 1,
                behind: 3
            })
            .as_deref(),
            Some("\u{2193}3")
        );
        assert_eq!(behind_text(Track::Ahead(1)), None);
        assert_eq!(behind_text(Track::UpToDate), None);
        assert_eq!(ahead_text(Track::Ahead(1)).as_deref(), Some("\u{2191}1"));
        assert_eq!(
            ahead_text(Track::Diverged {
                ahead: 2,
                behind: 1
            })
            .as_deref(),
            Some("\u{2191}2")
        );
        assert_eq!(ahead_text(Track::Behind(1)), None);
        assert_eq!(ahead_text(Track::None), None);
    }

    #[test]
    fn counts_read_as_arrows() {
        assert_eq!(counts_text(Track::UpToDate), None);
        assert_eq!(counts_text(Track::None), None);
        assert_eq!(counts_text(Track::Gone), None);
        assert_eq!(counts_text(Track::Ahead(3)).as_deref(), Some("\u{2191}3"));
        assert_eq!(counts_text(Track::Behind(2)).as_deref(), Some("\u{2193}2"));
        assert_eq!(
            counts_text(Track::Diverged {
                ahead: 1,
                behind: 12
            })
            .as_deref(),
            Some("\u{2191}1 \u{2193}12")
        );
    }

    fn state(name: &str, upstream: Option<&str>, track: Track) -> BranchState {
        BranchState {
            name: name.to_string(),
            full_ref: format!("refs/heads/{name}"),
            head: oid(b'h'),
            upstream: upstream.map(str::to_string),
            track,
            worktree: None,
        }
    }

    fn branch(name: &str, full_ref: &str, head: u8) -> Branch {
        Branch {
            name: BranchName(full_ref.rsplit('/').next().unwrap_or(name).to_string()),
            full_ref: full_ref.to_string(),
            kind: if full_ref.starts_with("refs/remotes/") {
                BranchKind::Remote
            } else {
                BranchKind::Local
            },
            head: oid(head),
            short_head: String::new(),
            commit_date: String::new(),
            subject: String::new(),
            is_current: false,
        }
    }

    #[test]
    fn the_candidates_come_from_the_refs_with_the_current_branch_first_and_its_lease() {
        let refs = Refs {
            branch: Some("main".to_string()),
            head: Some(oid(b'h')),
            branches: vec![
                branch("main", "refs/heads/main", b'h'),
                branch("origin/main", "refs/remotes/origin/main", b'r'),
            ],
            tags: Vec::new(),
            upstreams: vec![
                state("feature/x", None, Track::None),
                state("main", Some("refs/remotes/origin/main"), Track::Ahead(1)),
                state("old", Some("refs/remotes/origin/gone"), Track::Gone),
            ],
            stash: None,
            stashes: Vec::new(),
            user_email: None,
        };
        let listed = candidates(&refs, None);
        let names: Vec<&str> = listed
            .iter()
            .map(|candidate| candidate.name.as_str())
            .collect();
        assert_eq!(names, ["main", "feature/x", "old"]);
        // The lease names what the tracking ref is at; a tracking ref Git no
        // longer lists leaves nothing to name.
        assert_eq!(
            listed[0].lease().map(|lease| lease.expected),
            Some(oid(b'r'))
        );
        assert_eq!(listed[1].lease(), None);
        assert_eq!(listed[2].lease(), None);
        assert_eq!(listed[1].to, "feature/x");
        assert_eq!(candidates(&refs, Some("feature/x")).len(), 1);
        assert!(candidates(&refs, Some("nope")).is_empty());
    }

    #[test]
    fn the_remote_is_named_by_the_tracking_ref() {
        assert_eq!(
            remote_of(Some("refs/remotes/origin/feature/x")).as_deref(),
            Some("origin")
        );
        assert_eq!(remote_of(Some("refs/remotes/upstream")).as_deref(), None);
        assert_eq!(remote_of(Some("refs/heads/main")), None);
        assert_eq!(remote_of(None), None);
    }
}
