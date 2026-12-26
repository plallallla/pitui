//! The cherry-pick, the revert and the reset dialogs as plain data: the
//! commits chosen in the history, oldest first, what Git predicts for them,
//! the switches, and the sentences the results read as. Nothing here runs
//! Git; the prediction is read by [`crate::git_io`] and lands through
//! [`crate::state::Session`], and the answer is a [`RefJob`] like every
//! other ref operation.
//!
//! A sequence is picked in the order the history lists it only when the
//! commits are read oldest first, so the history hands them over reversed;
//! nothing here reorders them, since Git picks in the order it is given and
//! a commit that builds on an earlier one conflicts with itself when it
//! comes first. A merge commit in the sequence asks which parent its change
//! is taken relative to, and the prediction waits for the answer as the
//! Merge button waits for the prediction.

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::pick_ops::{
    PickOutcome, PickPreview, PickReport, PickRequest, RevertRequest, Step,
};
use pitui_git::desktop::reset_ops::{ResetMode, ResetReport, ResetScope, backup_name};

use crate::ref_actions::{RefJob, RefOutcome, name_problem};
use crate::state::plural;
use crate::text_input::TextInput;

/// Which way the commits go: their change comes in, or goes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickKind {
    CherryPick,
    Revert,
}

impl PickKind {
    /// The operation as a sentence names it.
    pub fn noun(self) -> &'static str {
        match self {
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }

    /// The button that runs it.
    pub fn verb(self) -> &'static str {
        match self {
            Self::CherryPick => "Cherry-pick",
            Self::Revert => "Revert",
        }
    }

    /// What Git does to each commit, as a sentence says it.
    fn doing(self) -> &'static str {
        match self {
            Self::CherryPick => "applied",
            Self::Revert => "undone",
        }
    }

    /// The operation once done, as the notice starts it.
    fn past(self) -> &'static str {
        match self {
            Self::CherryPick => "Cherry-picked",
            Self::Revert => "Reverted",
        }
    }
}

/// One commit of the sequence as the history shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenCommit {
    pub oid: CommitHash,
    pub short: String,
    pub subject: String,
}

/// A commit the list names, as a menu or a dialog takes it: the commit, where
/// HEAD is, the commits a pick from it would take, and whether Git still has
/// the object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitChoice {
    pub oid: CommitHash,
    pub short: String,
    pub subject: String,
    pub is_head: bool,
    pub commits: Vec<ChosenCommit>,
    pub present: bool,
}

/// A parent of a merge commit of the sequence, as the mainline rows name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentChoice {
    /// Numbered from `1`, as Git numbers it.
    pub number: usize,
    pub short: String,
    /// The parent's subject when the history holds it.
    pub subject: Option<String>,
}

/// Why the button waits although the dialog is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickBlock {
    /// HEAD is detached: the commits would land on no branch.
    Detached,
    /// No commit is chosen.
    Nothing,
    /// A merge commit is among the commits and no parent is chosen yet.
    Mainline,
    /// The choice changed since Git predicted the outcome.
    Stale,
    /// Git is reading the prediction.
    Reading,
    /// Git could not predict the sequence.
    Unknown(String),
}

/// What the pick or the revert dialog asks: which commits, in which order,
/// whether the new commits record where they came from, and the parent of a
/// merge commit.
#[derive(Clone, Debug, PartialEq)]
pub struct PickDraft {
    pub kind: PickKind,
    /// The branch the commits land on, short; `None` while HEAD is detached.
    pub branch: Option<String>,
    /// The commits, oldest first.
    pub commits: Vec<ChosenCommit>,
    /// The parents of the merge commits, numbered from `1`; empty when no
    /// commit of the sequence is a merge. One number serves the sequence.
    pub parents: Vec<ParentChoice>,
    /// `-x`: each new commit's message records where the change came from.
    pub record_origin: bool,
    /// Which parent a merge's change is taken relative to, from `1`.
    pub mainline: Option<usize>,
    /// What Git predicted for [`Self::previewed`]; `Err` when Git could not
    /// say, with its words.
    pub preview: Option<Result<PickPreview, String>>,
    /// The request the prediction was read for; another one makes the
    /// prediction stale.
    pub previewed: Option<String>,
    /// Why Git refused the last answer, when it did.
    pub error: Option<String>,
}

impl PickDraft {
    /// The dialog as it opens over `commits`, oldest first, with the parents
    /// of their merges; nothing predicted yet.
    pub fn new(
        kind: PickKind,
        branch: Option<String>,
        commits: Vec<ChosenCommit>,
        parents: Vec<ParentChoice>,
    ) -> Self {
        Self {
            kind,
            branch,
            commits,
            parents,
            record_origin: false,
            mainline: None,
            preview: None,
            previewed: None,
            error: None,
        }
    }

    /// The direction, named first: `Cherry-pick 3 commits onto main`,
    /// `Revert abc12345 on main`.
    pub fn title(&self) -> String {
        let where_ = self
            .branch
            .as_deref()
            .map(|branch| format!(" onto {branch}"))
            .unwrap_or_default();
        let what = match self.commits.len() {
            0 => "\u{2026}".to_string(),
            1 => self.commits[0].short.clone(),
            count => format!("{count} commits"),
        };
        format!("{} {what}{where_}", self.kind.verb())
    }

    /// The request as the prediction was keyed: the commits in order and the
    /// parent chosen.
    pub fn request_key(&self) -> String {
        let mut key: Vec<String> = self
            .commits
            .iter()
            .map(|commit| commit.oid.0.clone())
            .collect();
        key.push(self.mainline.map_or(String::new(), |n| n.to_string()));
        key.join(" ")
    }

    /// Whether the prediction on screen is for the request as it stands.
    pub fn stale(&self) -> bool {
        self.previewed.as_deref() != Some(self.request_key().as_str())
    }

    /// Whether a merge commit is among the commits, so a parent is asked for.
    pub fn needs_mainline(&self) -> bool {
        !self.parents.is_empty()
    }

    /// Whether the request is complete enough to ask Git for a prediction.
    pub fn complete(&self) -> bool {
        !self.commits.is_empty() && (!self.needs_mainline() || self.mainline.is_some())
    }

    /// Why the button waits; `None` when it can run.
    pub fn blocked(&self) -> Option<PickBlock> {
        if self.commits.is_empty() {
            return Some(PickBlock::Nothing);
        }
        if self.branch.is_none() {
            return Some(PickBlock::Detached);
        }
        if self.needs_mainline() && self.mainline.is_none() {
            return Some(PickBlock::Mainline);
        }
        match &self.preview {
            None => Some(PickBlock::Reading),
            Some(_) if self.stale() => Some(PickBlock::Stale),
            Some(Err(reason)) => Some(PickBlock::Unknown(reason.clone())),
            Some(Ok(_)) => None,
        }
    }

    /// The commits as the request names them.
    fn oids(&self) -> Vec<CommitHash> {
        self.commits
            .iter()
            .map(|commit| commit.oid.clone())
            .collect()
    }

    /// What is asked of Git for a cherry-pick.
    pub fn pick_request(&self) -> PickRequest {
        PickRequest {
            commits: self.oids(),
            record_origin: self.record_origin,
            mainline: self.mainline,
        }
    }

    /// What is asked of Git for a revert.
    pub fn revert_request(&self) -> RevertRequest {
        RevertRequest {
            commits: self.oids(),
            mainline: self.mainline,
        }
    }

    /// What Git's prediction is read for; `None` until the request is
    /// complete.
    pub fn preview_request(&self) -> Option<Result<PickRequest, RevertRequest>> {
        if !self.complete() {
            return None;
        }
        Some(match self.kind {
            PickKind::CherryPick => Ok(self.pick_request()),
            PickKind::Revert => Err(self.revert_request()),
        })
    }

    /// The job the answer becomes; `Err` with the sentence saying why it
    /// cannot, which the dialog shows in place of a refusal.
    pub fn job(&self) -> Result<RefJob, String> {
        match self.blocked() {
            Some(PickBlock::Nothing) => Err("Choose a commit.".to_string()),
            Some(PickBlock::Detached) => Err(format!(
                "HEAD is detached; check out a branch to {} onto.",
                self.kind.noun()
            )),
            Some(PickBlock::Mainline) => Err(
                "A merge commit is among these: choose the parent its change is taken \
                 relative to."
                    .to_string(),
            ),
            Some(PickBlock::Stale) | Some(PickBlock::Reading) => {
                Err("Check the sequence before running it.".to_string())
            }
            Some(PickBlock::Unknown(reason)) => Err(reason),
            None => {
                let branch = self.branch.clone();
                Ok(match self.kind {
                    PickKind::CherryPick => RefJob::CherryPick {
                        request: self.pick_request(),
                        branch,
                    },
                    PickKind::Revert => RefJob::Revert {
                        request: self.revert_request(),
                        branch,
                    },
                })
            }
        }
    }

    /// Whether the switch is one of this kind: a revert records no origin.
    pub fn offers_origin(&self) -> bool {
        self.kind == PickKind::CherryPick
    }

    /// What Git predicts, in lines: one per commit, then what Git could not
    /// say.
    pub fn preview_lines(&self) -> Vec<String> {
        let Some(Ok(preview)) = &self.preview else {
            return Vec::new();
        };
        let mut lines: Vec<String> = preview
            .steps
            .iter()
            .map(|step| step_line(step, self.kind))
            .collect();
        if preview.steps.iter().any(|step| !step.conflicts.is_empty()) {
            lines.push(
                "Git stops the sequence on the first conflict; the strip then offers to \
                 resolve, skip or abort."
                    .to_string(),
            );
        }
        lines
    }
}

/// One commit of the prediction as a sentence.
fn step_line(step: &Step, kind: PickKind) -> String {
    let mut line = format!("{} {} \u{2014} {}", step.short, kind.doing(), step.subject);
    if let Some(reason) = &step.unknown {
        line.push_str(&format!(" Git could not predict it: {reason}"));
    } else if step.already_there {
        line.push_str(if kind == PickKind::CherryPick {
            " Its change is in HEAD already; Git stops on it as empty."
        } else {
            " Its change is out of HEAD already; Git refuses to revert it."
        });
    } else if !step.conflicts.is_empty() {
        line.push_str(&format!(
            " Conflicts predicted in {} file{}: {}.",
            step.conflicts.len(),
            plural(step.conflicts.len()),
            step.conflicts
                .iter()
                .map(|path| path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    line
}

/// Why a reset waits although the dialog is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResetBlock {
    /// Unmerged paths: Git refuses to reset over them.
    Conflicts,
    /// The backup ref's name cannot be one.
    BackupName(String),
    /// What a reset would touch is being counted.
    Counting,
}

/// What the reset dialog asks: which commit the branch moves to, by which
/// mode, and whether a backup ref keeps the commit it moves from.
#[derive(Clone, Debug, PartialEq)]
pub struct ResetDraft {
    /// The branch reset, short; `None` while HEAD is detached.
    pub branch: Option<String>,
    pub target: CommitHash,
    pub short: String,
    pub subject: String,
    /// Where the branch is now: its short id and subject; `None` while the
    /// branch is unborn.
    pub from: Option<(String, String)>,
    pub mode: ResetMode,
    /// The tracked paths with changes, staged or unstaged, as the changes
    /// list shows them: what a hard reset discards.
    pub changed_paths: Vec<String>,
    /// What a reset would touch, counted; `Err` when Git could not say.
    pub scope: Option<Result<ResetScope, String>>,
    /// Whether a backup ref is created at the commit the branch moves from
    /// first; on unless the branch is unborn, which has nothing to back up.
    pub backup: bool,
    /// The backup ref's name, as typed; `backup/<branch>-<n>` when opened.
    pub backup_name: TextInput,
    /// Why Git refused the last answer, when it did.
    pub error: Option<String>,
}

impl ResetDraft {
    /// The dialog as it opens: Git's default mode, a backup on with the name
    /// `backup_name` proposes, nothing counted yet.
    pub fn new(
        branch: Option<String>,
        target: CommitHash,
        short: String,
        subject: String,
        from: Option<(String, String)>,
        changed_paths: Vec<String>,
        backup_name: String,
    ) -> Self {
        let backup = from.is_some();
        Self {
            branch,
            target,
            short,
            subject,
            from,
            mode: ResetMode::Mixed,
            changed_paths,
            scope: None,
            backup,
            backup_name: typed(&backup_name),
            error: None,
        }
    }

    /// The direction, named first: `Reset main to abc12345`.
    pub fn title(&self) -> String {
        format!(
            "Reset {} to {}",
            self.branch.as_deref().unwrap_or("HEAD"),
            self.short
        )
    }

    /// Whether the mode discards working tree changes.
    pub fn hard(&self) -> bool {
        self.mode == ResetMode::Hard
    }

    /// Whether changes to tracked paths would be discarded: what Git counted
    /// where it counted, else what the changes list held when the dialog
    /// opened.
    pub fn discards(&self) -> bool {
        match &self.scope {
            Some(Ok(scope)) => scope.staged + scope.unstaged > 0,
            _ => !self.changed_paths.is_empty(),
        }
    }

    /// Whether the reset asks before it runs: a hard reset with something to
    /// lose, and nothing else.
    pub fn asks(&self) -> bool {
        self.hard() && self.discards()
    }

    /// Why Reset waits; `None` when it can run.
    pub fn blocked(&self) -> Option<ResetBlock> {
        if let Some(Ok(scope)) = &self.scope
            && scope.conflicts > 0
        {
            return Some(ResetBlock::Conflicts);
        }
        if self.backup {
            let name = self.backup_name.text().trim();
            if let Some(problem) = name_problem(name) {
                return Some(ResetBlock::BackupName(problem));
            }
        }
        match &self.scope {
            None => Some(ResetBlock::Counting),
            Some(Err(_)) => None,
            Some(Ok(_)) => None,
        }
    }

    /// What the mode does to the reference, the index and the working tree,
    /// as one sentence each.
    pub fn mode_text(&self) -> &'static str {
        match self.mode {
            ResetMode::Soft => {
                "Moves the branch. The index and the working tree stay: what differs from \
                 the target is staged afterwards."
            }
            ResetMode::Mixed => {
                "Moves the branch and resets the index to the target. Working tree \
                 changes stay, unstaged."
            }
            ResetMode::Hard => {
                "Moves the branch and resets the index and the working tree to the \
                 target. Changes to tracked files are discarded; untracked files stay."
            }
        }
    }

    /// The paths a hard reset would discard, in lines: each path, and a
    /// count when the list is cut.
    pub fn lost_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .changed_paths
            .iter()
            .take(LOST_PATHS_SHOWN)
            .cloned()
            .collect();
        let hidden = self.changed_paths.len().saturating_sub(LOST_PATHS_SHOWN);
        if hidden > 0 {
            lines.push(format!("and {hidden} more"));
        }
        lines
    }

    /// What the scope counts say, in one sentence; `None` until Git counted.
    pub fn scope_text(&self) -> Option<String> {
        let scope = self.scope.as_ref()?.as_ref().ok()?;
        let mut parts: Vec<String> = Vec::new();
        if scope.staged > 0 {
            parts.push(format!("{} staged", scope.staged));
        }
        if scope.unstaged > 0 {
            parts.push(format!("{} unstaged", scope.unstaged));
        }
        if scope.untracked > 0 {
            parts.push(format!("{} untracked", scope.untracked));
        }
        if scope.conflicts > 0 {
            parts.push(format!("{} unmerged", scope.conflicts));
        }
        Some(if parts.is_empty() {
            "The working tree and the index are clean.".to_string()
        } else {
            format!(
                "{} path{} changed: {}",
                scope_count(scope),
                plural(scope_count(scope)),
                parts.join(", ")
            )
        })
    }

    /// The job the answer becomes; `Err` with the sentence saying why it
    /// cannot.
    pub fn job(&self) -> Result<RefJob, String> {
        match self.blocked() {
            Some(ResetBlock::Conflicts) => Err(
                "Unmerged paths: settle the operation in progress before resetting.".to_string(),
            ),
            Some(ResetBlock::BackupName(problem)) => Err(problem),
            Some(ResetBlock::Counting) => {
                Err("Wait for Git to count what this resets.".to_string())
            }
            None => Ok(RefJob::Reset {
                target: self.target.clone(),
                mode: self.mode,
                backup: self
                    .backup
                    .then(|| self.backup_name.text().trim().to_string())
                    .filter(|name| !name.is_empty()),
                branch: self.branch.clone(),
            }),
        }
    }
}

/// How many paths the dialog lists before it counts the rest.
const LOST_PATHS_SHOWN: usize = 8;

fn scope_count(scope: &ResetScope) -> usize {
    scope.staged + scope.unstaged + scope.untracked + scope.conflicts
}

/// The name of the backup ref of `branch` that no existing branch has: what
/// [`backup_name`] proposes with the smallest number from one on in place of
/// the time, among the branches of `existing`.
pub fn next_backup_name(branch: Option<&str>, existing: &[String]) -> String {
    let prefix = backup_name(branch, "");
    let taken: Vec<&str> = existing
        .iter()
        .filter_map(|name| name.strip_prefix(&prefix))
        .collect();
    (1..)
        .map(|n| n.to_string())
        .find(|n| !taken.contains(&n.as_str()))
        .map_or_else(|| format!("{prefix}1"), |n| format!("{prefix}{n}"))
}

/// A field holding `text`, the caret at its end.
fn typed(text: &str) -> TextInput {
    let mut input = TextInput::default();
    input.set_text(text);
    input
}

/// Lines of what Git said that a notice carries, and a count of the rest.
const SAID_LINES_SHOWN: usize = 6;

/// What a cherry-pick or a revert did, as the status bar says it; a sequence
/// that stopped leaves its conflicts to the operation strip, and the banner
/// carries what Git said about it.
pub fn pick_outcome(report: &PickReport, kind: PickKind, branch: Option<&str>) -> RefOutcome {
    let where_ = branch
        .map(|branch| format!(" onto {branch}"))
        .unwrap_or_default();
    match &report.outcome {
        PickOutcome::Applied { from, to, applied } => RefOutcome::done(format!(
            "{} {} commit{}{where_} ({} \u{2192} {}).",
            kind.past(),
            applied,
            plural(*applied),
            from.short(),
            to.short()
        )),
        PickOutcome::Stopped {
            at,
            done,
            remaining,
            conflicts,
        } => {
            let progress = match (*done, *remaining) {
                (0, 0) => "nothing applied before it, nothing queued after it".to_string(),
                (0, remaining) => format!(
                    "{remaining} commit{} still queued after it",
                    plural(remaining)
                ),
                (done, 0) => format!("{} commit{} applied before it", done, plural(done)),
                (done, remaining) => format!(
                    "{done} commit{} applied before it, {remaining} still queued after it",
                    plural(done)
                ),
            };
            let how = if conflicts.is_empty() {
                format!(
                    "Git stopped on an empty {noun}: its change is {already} HEAD already. Skip it \
                     or abort from the operation strip.",
                    noun = kind.noun(),
                    already = if kind == PickKind::CherryPick {
                        "in"
                    } else {
                        "out of"
                    }
                )
            } else {
                format!(
                    "Conflicts in {} \u{2014} resolve them from the operation strip.",
                    paths_text(conflicts)
                )
            };
            RefOutcome {
                message: format!(
                    "The {} stopped at {}: {progress}. {how}",
                    kind.noun(),
                    at.short()
                ),
                warning: said_lines(&report.said),
                deleted: None,
            }
        }
    }
}

/// What a reset did, as the status bar says it; `discarded` is how many paths
/// had staged or unstaged changes before it ran, which a hard reset threw away
/// and the other modes kept.
pub fn reset_outcome(report: &ResetReport, branch: Option<&str>, discarded: usize) -> RefOutcome {
    let mut message = format!(
        "Reset {} to {} ({}).",
        branch.unwrap_or("HEAD"),
        report.to.short(),
        report.mode.name()
    );
    if let Some(backup) = &report.backup {
        message.push_str(&format!(
            " The commits before are kept on {backup}, which holds committed history only."
        ));
    }
    let warning = match report.mode {
        ResetMode::Hard if discarded > 0 => Some(format!(
            "Changes to {discarded} path{} in the working tree and the index were discarded; the \
             reflog records only where HEAD has been, not these.",
            plural(discarded)
        )),
        ResetMode::Soft if discarded > 0 => {
            message.push_str(" Uncommitted changes are staged now.");
            None
        }
        ResetMode::Mixed if discarded > 0 => {
            message.push_str(" Uncommitted changes are unstaged now.");
            None
        }
        _ => None,
    };
    RefOutcome {
        message,
        warning,
        deleted: None,
    }
}

/// The paths as one list, `a.txt, src/b.rs`.
fn paths_text(paths: &[GitPath]) -> String {
    paths
        .iter()
        .map(|path| path.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The first lines of what Git said as one sentence, with a count of the rest;
/// `None` when Git said nothing worth showing.
pub(crate) fn said_lines(said: &[String]) -> Option<String> {
    if said.is_empty() {
        return None;
    }
    let mut text = said
        .iter()
        .take(SAID_LINES_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    let hidden = said.len().saturating_sub(SAID_LINES_SHOWN);
    if hidden == 1 {
        text.push_str(" \u{2026} and 1 more line");
    } else if hidden > 1 {
        text.push_str(&format!(" \u{2026} and {hidden} more lines"));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::GitPath;

    fn commit(short: &str, subject: &str) -> ChosenCommit {
        ChosenCommit {
            oid: CommitHash(short.repeat(5)[..40].to_string()),
            short: short.to_string(),
            subject: subject.to_string(),
        }
    }

    fn draft(kind: PickKind, commits: Vec<ChosenCommit>) -> PickDraft {
        PickDraft::new(kind, Some("main".to_string()), commits, Vec::new())
    }

    fn preview(steps: Vec<Step>) -> Result<PickPreview, String> {
        Ok(PickPreview {
            steps,
            branch: Some("main".to_string()),
        })
    }

    fn step(short: &str, subject: &str, conflicts: Vec<&str>) -> Step {
        Step {
            oid: CommitHash(short.repeat(5)[..40].to_string()),
            short: short.to_string(),
            subject: subject.to_string(),
            conflicts: conflicts.into_iter().map(GitPath::from).collect(),
            unknown: None,
            already_there: false,
        }
    }

    #[test]
    fn the_title_names_the_direction_the_commits_and_the_branch() {
        let one = draft(PickKind::CherryPick, vec![commit("abc12345", "Fix")]);
        assert_eq!(one.title(), "Cherry-pick abc12345 onto main");
        assert_eq!(one.kind.noun(), "cherry-pick");
        let two = draft(
            PickKind::Revert,
            vec![commit("abc12345", "Fix"), commit("def67890", "Add")],
        );
        assert_eq!(two.title(), "Revert 2 commits onto main");
        assert_eq!(two.kind.verb(), "Revert");
        let mut detached = draft(PickKind::Revert, vec![commit("abc12345", "Fix")]);
        detached.branch = None;
        assert_eq!(detached.title(), "Revert abc12345");
        let none = draft(PickKind::CherryPick, Vec::new());
        assert_eq!(none.title(), "Cherry-pick \u{2026} onto main");
    }

    #[test]
    fn nothing_runs_before_git_predicted_exactly_this_request() {
        let mut draft = draft(
            PickKind::CherryPick,
            vec![commit("abc12345", "Fix"), commit("def67890", "Add")],
        );
        assert_eq!(draft.blocked(), Some(PickBlock::Reading));
        assert_eq!(
            draft.job(),
            Err("Check the sequence before running it.".to_string())
        );
        // A prediction lands for the request as it stands.
        draft.preview = Some(preview(vec![
            step("abc12345", "Fix", Vec::new()),
            step("def67890", "Add", Vec::new()),
        ]));
        draft.previewed = Some(draft.request_key());
        assert_eq!(draft.blocked(), None);
        let job = draft.job().expect("runs once predicted");
        assert!(matches!(job, RefJob::CherryPick { .. }));
        // The origin switch is not part of the prediction: the job carries it.
        draft.record_origin = true;
        assert_eq!(draft.blocked(), None);
        let RefJob::CherryPick { request, branch } = draft.job().unwrap() else {
            unreachable!()
        };
        assert!(request.record_origin);
        assert_eq!(request.commits.len(), 2);
        assert_eq!(branch.as_deref(), Some("main"));
        // A commit chosen since makes the prediction stale.
        draft.commits.push(commit("11111111", "Later"));
        assert_eq!(draft.blocked(), Some(PickBlock::Stale));
    }

    #[test]
    fn a_merge_commit_asks_for_its_parent_first() {
        let parents = vec![
            ParentChoice {
                number: 1,
                short: "11111111".to_string(),
                subject: Some("main side".to_string()),
            },
            ParentChoice {
                number: 2,
                short: "22222222".to_string(),
                subject: None,
            },
        ];
        let mut merge = PickDraft::new(
            PickKind::CherryPick,
            Some("main".to_string()),
            vec![commit("abc12345", "Merge side")],
            parents,
        );
        assert!(merge.needs_mainline());
        assert!(!merge.complete());
        assert_eq!(
            draft_job(&merge),
            Err(
                "A merge commit is among these: choose the parent its change is taken relative to."
                    .to_string()
            )
        );
        assert_eq!(merge.preview_request(), None);
        merge.mainline = Some(1);
        assert!(merge.complete());
        assert!(matches!(
            merge.preview_request(),
            Some(Ok(PickRequest {
                mainline: Some(1),
                ..
            }))
        ));
        merge.preview = Some(preview(vec![step("abc12345", "Merge side", Vec::new())]));
        merge.previewed = Some(merge.request_key());
        assert_eq!(merge.blocked(), None);
        // Another parent makes the prediction stale.
        merge.mainline = Some(2);
        assert_eq!(merge.blocked(), Some(PickBlock::Stale));
    }

    fn draft_job(draft: &PickDraft) -> Result<RefJob, String> {
        draft.job()
    }

    #[test]
    fn a_revert_records_no_origin_and_a_detached_head_takes_neither() {
        let mut revert = draft(PickKind::Revert, vec![commit("abc12345", "Fix")]);
        assert!(!revert.offers_origin());
        revert.record_origin = true;
        revert.preview = Some(preview(vec![step("abc12345", "Fix", Vec::new())]));
        revert.previewed = Some(revert.request_key());
        let RefJob::Revert { request, branch } = revert.job().unwrap() else {
            unreachable!("a revert")
        };
        assert_eq!(request.commits[0].0, "abc12345".repeat(5));
        assert_eq!(request.mainline, None);
        assert_eq!(branch.as_deref(), Some("main"));
        revert.branch = None;
        assert_eq!(revert.blocked(), Some(PickBlock::Detached));
        assert_eq!(
            revert.job(),
            Err("HEAD is detached; check out a branch to revert onto.".to_string())
        );
        let empty = draft(PickKind::CherryPick, Vec::new());
        assert_eq!(empty.blocked(), Some(PickBlock::Nothing));
        assert_eq!(empty.job(), Err("Choose a commit.".to_string()));
    }

    #[test]
    fn a_failed_prediction_is_the_sentence_and_not_a_prediction() {
        let mut draft = draft(PickKind::CherryPick, vec![commit("abc12345", "Fix")]);
        draft.preview = Some(Err("no such commit".to_string()));
        draft.previewed = Some(draft.request_key());
        assert_eq!(
            draft.blocked(),
            Some(PickBlock::Unknown("no such commit".to_string()))
        );
        assert_eq!(draft.job(), Err("no such commit".to_string()));
        assert!(draft.preview_lines().is_empty());
    }

    #[test]
    fn the_prediction_lines_say_what_each_step_does() {
        let mut sequence = draft(
            PickKind::CherryPick,
            vec![commit("abc12345", "Fix"), commit("def67890", "Add")],
        );
        let mut unknown = step("def67890", "Add", Vec::new());
        unknown.unknown = Some("a root commit".to_string());
        sequence.preview = Some(preview(vec![
            step("abc12345", "Fix", vec!["a.txt", "src/b.rs"]),
            unknown,
        ]));
        sequence.previewed = Some(sequence.request_key());
        assert_eq!(
            sequence.preview_lines(),
            [
                "abc12345 applied \u{2014} Fix Conflicts predicted in 2 files: a.txt, \
                 src/b.rs."
                    .to_string(),
                "def67890 applied \u{2014} Add Git could not predict it: a root commit".to_string(),
                "Git stops the sequence on the first conflict; the strip then offers to \
                 resolve, skip or abort."
                    .to_string(),
            ]
        );
        let mut there = step("abc12345", "Fix", Vec::new());
        there.already_there = true;
        sequence.preview = Some(preview(vec![there]));
        assert_eq!(
            sequence.preview_lines(),
            [
                "abc12345 applied \u{2014} Fix Its change is in HEAD already; Git stops on it \
              as empty."
                    .to_string()
            ]
        );
        let mut revert = draft(PickKind::Revert, vec![commit("abc12345", "Fix")]);
        let mut there = step("abc12345", "Fix", Vec::new());
        there.already_there = true;
        revert.preview = Some(preview(vec![there]));
        assert_eq!(
            revert.preview_lines(),
            [
                "abc12345 undone \u{2014} Fix Its change is out of HEAD already; Git refuses \
              to revert it."
                    .to_string()
            ]
        );
    }

    fn reset() -> ResetDraft {
        ResetDraft::new(
            Some("main".to_string()),
            CommitHash("abc12345abc12345abc12345abc12345".to_string()),
            "abc12345".to_string(),
            "Fix".to_string(),
            Some(("def67890".to_string(), "Add".to_string())),
            vec!["a.txt".to_string(), "src/b.rs".to_string()],
            "backup/main-1".to_string(),
        )
    }

    fn scope(conflicts: usize) -> ResetScope {
        ResetScope {
            head: Some(CommitHash("def67890def67890def67890def67890".to_string())),
            short: "def67890".to_string(),
            subject: "Add".to_string(),
            staged: 2,
            unstaged: 1,
            untracked: 3,
            conflicts,
        }
    }

    #[test]
    fn a_reset_waits_for_its_count_and_refuses_over_unmerged_paths() {
        let mut draft = reset();
        assert_eq!(draft.title(), "Reset main to abc12345");
        assert_eq!(draft.blocked(), Some(ResetBlock::Counting));
        assert_eq!(
            draft.job(),
            Err("Wait for Git to count what this resets.".to_string())
        );
        draft.scope = Some(Ok(scope(1)));
        assert_eq!(draft.blocked(), Some(ResetBlock::Conflicts));
        assert_eq!(
            draft.job(),
            Err("Unmerged paths: settle the operation in progress before resetting.".to_string())
        );
        assert_eq!(
            draft.scope_text().as_deref(),
            Some("7 paths changed: 2 staged, 1 unstaged, 3 untracked, 1 unmerged")
        );
        draft.scope = Some(Ok(scope(0)));
        assert_eq!(draft.blocked(), None);
        assert_eq!(
            draft.scope_text().as_deref(),
            Some("6 paths changed: 2 staged, 1 unstaged, 3 untracked")
        );
        // A count Git could not make is shown, not refused: Git judges again.
        draft.scope = Some(Err("no repository".to_string()));
        assert_eq!(draft.blocked(), None);
        assert_eq!(draft.scope_text(), None);
    }

    #[test]
    fn a_reset_job_carries_the_mode_the_backup_and_the_branch() {
        let mut draft = reset();
        draft.scope = Some(Ok(scope(0)));
        assert!(
            draft.backup,
            "a backup is on unless there is nothing to back up"
        );
        let RefJob::Reset {
            target,
            mode,
            backup,
            branch,
        } = draft.job().unwrap()
        else {
            unreachable!("a reset")
        };
        assert_eq!(target.short(), "abc12345");
        assert_eq!(mode, ResetMode::Mixed);
        assert_eq!(backup.as_deref(), Some("backup/main-1"));
        assert_eq!(branch.as_deref(), Some("main"));
        draft.backup_name.set_text("bad..name");
        assert_eq!(
            draft.blocked(),
            Some(ResetBlock::BackupName(
                "A name cannot contain \"..\".".to_string()
            ))
        );
        draft.backup = false;
        assert_eq!(draft.blocked(), None);
        let RefJob::Reset { backup, .. } = draft.job().unwrap() else {
            unreachable!()
        };
        assert_eq!(backup, None);
        // An unborn branch has nothing to back up.
        let unborn = ResetDraft::new(
            None,
            CommitHash("abc12345abc12345abc12345abc12345".to_string()),
            "abc12345".to_string(),
            "Fix".to_string(),
            None,
            Vec::new(),
            "backup/HEAD-1".to_string(),
        );
        assert!(!unborn.backup);
        assert_eq!(unborn.title(), "Reset HEAD to abc12345");
    }

    #[test]
    fn a_hard_reset_lists_what_is_lost_and_counts_the_rest() {
        let mut draft = reset();
        for path in ["c", "d", "e", "f", "g", "h", "i", "j", "k"] {
            draft.changed_paths.push(path.to_string());
        }
        assert_eq!(draft.lost_lines().len(), 9);
        assert_eq!(draft.lost_lines().last().unwrap(), "and 3 more");
        assert_eq!(draft.lost_lines()[0], "a.txt");
        assert!(!draft.hard());
        assert_eq!(
            draft.mode_text(),
            "Moves the branch and resets the index to the target. Working tree changes \
             stay, unstaged."
        );
        draft.mode = ResetMode::Hard;
        assert!(draft.hard());
        assert!(draft.mode_text().contains("discarded"));
        draft.mode = ResetMode::Soft;
        assert!(draft.mode_text().contains("staged afterwards"));
    }

    #[test]
    fn the_backup_name_is_the_first_free_number_under_the_prefix() {
        let existing = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            next_backup_name(Some("main"), &existing(&["main", "backup/main-1"])),
            "backup/main-2"
        );
        assert_eq!(
            next_backup_name(Some("main"), &existing(&["main", "backup/main-2"])),
            "backup/main-1"
        );
        assert_eq!(
            next_backup_name(Some("main"), &existing(&["main"])),
            "backup/main-1"
        );
        // Every slash of the branch becomes a dash, so the name stays one
        // component after the prefix; a name that only looks like it does not
        // take the number.
        assert_eq!(
            next_backup_name(
                Some("feature/x"),
                &existing(&["feature/x", "backup/feature-x-1", "backup/feature/x-1"])
            ),
            "backup/feature-x-2"
        );
        assert_eq!(next_backup_name(None, &[]), "backup/HEAD-1");
        assert_eq!(next_backup_name(Some(""), &[]), "backup/HEAD-1");
    }

    fn report(outcome: PickOutcome, said: &[&str]) -> PickReport {
        PickReport {
            from: commit("def67890", "Add").oid,
            outcome,
            said: said.iter().map(|line| line.to_string()).collect(),
        }
    }

    #[test]
    fn a_pick_that_went_through_says_how_many_and_where() {
        let outcome = PickOutcome::Applied {
            from: commit("abc12345", "Fix").oid,
            to: commit("def67890", "Add").oid,
            applied: 3,
        };
        let done = pick_outcome(
            &report(outcome.clone(), &["Auto-merging f.txt"]),
            PickKind::CherryPick,
            Some("main"),
        );
        assert_eq!(
            done.message,
            "Cherry-picked 3 commits onto main (abc12345 \u{2192} def67890)."
        );
        assert_eq!(done.warning, None);
        let one = pick_outcome(
            &report(
                PickOutcome::Applied {
                    from: commit("abc12345", "Fix").oid,
                    to: commit("def67890", "Add").oid,
                    applied: 1,
                },
                &[],
            ),
            PickKind::Revert,
            None,
        );
        assert_eq!(
            one.message,
            "Reverted 1 commit (abc12345 \u{2192} def67890)."
        );
    }

    #[test]
    fn a_pick_that_stopped_names_the_commit_and_leaves_the_conflicts_to_the_strip() {
        let stopped = |conflicts: &[&str], remaining: usize| PickOutcome::Stopped {
            at: commit("abc12345", "Fix").oid,
            done: 1,
            remaining,
            conflicts: conflicts.iter().map(|path| GitPath::from(*path)).collect(),
        };
        let said = [
            "Auto-merging a.txt",
            "CONFLICT (content): Merge conflict in a.txt",
            "CONFLICT (content): Merge conflict in src/b.rs",
            "hint: After resolving the conflicts, mark them with",
            "hint: by running: git add <file>...",
            "hint: commit",
            "hint: and then continue with: git cherry-pick --continue",
        ];
        let stopped_at = pick_outcome(
            &report(stopped(&["a.txt", "src/b.rs"], 2), &said),
            PickKind::CherryPick,
            Some("main"),
        );
        assert_eq!(
            stopped_at.message,
            "The cherry-pick stopped at abc12345: 1 commit applied before it, 2 still queued after \
             it. Conflicts in a.txt, src/b.rs \u{2014} resolve them from the operation strip."
        );
        assert_eq!(
            stopped_at.warning.as_deref(),
            Some(
                "Auto-merging a.txt CONFLICT (content): Merge conflict in a.txt CONFLICT \
                 (content): Merge conflict in src/b.rs hint: After resolving the conflicts, mark \
                 them with hint: by running: git add <file>... hint: commit \u{2026} and 1 more \
                 line"
            )
        );
        // Nothing left to apply and nothing applied reads as such.
        let first = pick_outcome(
            &report(stopped(&["a.txt"], 0), &[]),
            PickKind::CherryPick,
            Some("main"),
        );
        assert_eq!(
            first.message,
            "The cherry-pick stopped at abc12345: 1 commit applied before it. Conflicts in a.txt \
             \u{2014} resolve them from the operation strip."
        );
        assert_eq!(first.warning, None);
        let unstarted = pick_outcome(
            &report(
                PickOutcome::Stopped {
                    at: commit("abc12345", "Fix").oid,
                    done: 0,
                    remaining: 0,
                    conflicts: Vec::new(),
                },
                &["The previous cherry-pick is now empty"],
            ),
            PickKind::CherryPick,
            Some("main"),
        );
        assert_eq!(
            unstarted.message,
            "The cherry-pick stopped at abc12345: nothing applied before it, nothing queued \
             after it. Git stopped on an empty cherry-pick: its change is in HEAD already. Skip \
             it or abort from the operation strip."
        );
        assert_eq!(
            unstarted.warning.as_deref(),
            Some("The previous cherry-pick is now empty")
        );
    }

    fn reset_report(mode: ResetMode, backup: Option<&str>) -> ResetReport {
        ResetReport {
            from: Some(commit("def67890", "Add").oid),
            to: commit("abc12345", "Fix").oid,
            mode,
            backup: backup.map(str::to_string),
        }
    }

    #[test]
    fn a_reset_notice_names_the_backup_and_never_promises_the_changes_back() {
        let mixed = reset_outcome(
            &reset_report(ResetMode::Mixed, Some("backup/main-1")),
            Some("main"),
            2,
        );
        assert_eq!(
            mixed.message,
            "Reset main to abc12345 (mixed). The commits before are kept on backup/main-1, which \
             holds committed history only. Uncommitted changes are unstaged now."
        );
        assert_eq!(mixed.warning, None);
        let soft = reset_outcome(&reset_report(ResetMode::Soft, None), Some("main"), 1);
        assert!(
            soft.message
                .ends_with("Uncommitted changes are staged now.")
        );
        assert_eq!(soft.warning, None);
        let hard = reset_outcome(
            &reset_report(ResetMode::Hard, Some("backup/main-1")),
            Some("main"),
            3,
        );
        assert_eq!(
            hard.message,
            "Reset main to abc12345 (hard). The commits before are kept on backup/main-1, which \
             holds committed history only."
        );
        assert_eq!(
            hard.warning.as_deref(),
            Some(
                "Changes to 3 paths in the working tree and the index were discarded; the reflog \
                 records only where HEAD has been, not these."
            )
        );
        // A clean working tree has nothing to warn about, and a detached HEAD
        // is named as such.
        let clean = reset_outcome(&reset_report(ResetMode::Hard, None), None, 0);
        assert_eq!(clean.message, "Reset HEAD to abc12345 (hard).");
        assert_eq!(clean.warning, None);
    }
}
