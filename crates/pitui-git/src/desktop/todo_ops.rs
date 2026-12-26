//! The interactive rebase of the desktop client: the plan — which commits Git
//! would replay, onto what, and which branches point into the range — the todo
//! this client writes in place of Git's own, and the run that hands Git the
//! todo and the rewritten messages through helper scripts, never through a
//! shell string of its own.
//!
//! What Git does here was verified with 2.54, and the code relies on it:
//!
//! * `git rebase -i` runs `GIT_SEQUENCE_EDITOR` once with the path of
//!   `.git/rebase-merge/git-rebase-todo`, and `GIT_EDITOR` once per `reword`
//!   and once per `squash` in replay order with the path of the message file
//!   it prepared — never for a `fixup`, which throws the message away, and
//!   never for a `pick` or an `edit`. So the messages are served in that
//!   order: numbered files next to the scripts, and a counter the script moves
//!   on; a fold that was not given a message keeps Git's prepared text.
//! * A todo of `drop` lines only is accepted by Git, which resets the branch
//!   to its base without a word, so it is refused here before Git runs; an
//!   empty todo makes Git exit with "nothing to do" after changing nothing;
//!   and a fold on the first kept line leaves Git stopped on a commit with no
//!   message, so that is refused too. A fold after a `drop` folds into the
//!   last kept commit before it, exactly as Git arranges it.
//! * A todo that changes nothing — every commit picked in order — is
//!   fast-forwarded: the commits keep their ids and the branch does not move,
//!   yet Git says "Successfully rebased". That sentence is the only sign of
//!   success in this case, because the repository reads the same before and
//!   after; without it a branch that did not move means Git refused, and the
//!   dirty tree that makes it refuse is read from Git's words.
//! * `edit` stops with the rebase in progress: `done` names the steps so far,
//!   `git-rebase-todo` the rest, `stopped-sha` the original commit, and
//!   `msgnum` counts every todo line, dropped ones included. A conflict stops
//!   the same way, with the unmerged path in the index.
//! * `rebase -i --root <branch>` rebases a branch that is not checked out by
//!   checking it out, exactly as a rebase onto an upstream does; `--root` with
//!   a commit as the positional would detach `HEAD`, so a root rebase names a
//!   branch or nothing at all. A detached `HEAD` is rebased as it stands.
//! * `rebase.autoStash` and `rebase.updateRefs` never decide: both flags are
//!   always named, as `merge_ops` names the autostash.
//! * `--update-refs` moves the other branches pointing into the range through
//!   `update-ref <ref>` lines of the todo, which Git writes after the line of
//!   the commit each ref points at; a todo that replaces Git's own has to
//!   carry them, so this one writes them in the same place. A ref whose
//!   commit is folded ends at the folded commit, and one whose commit is
//!   dropped at the commit before it, exactly as with Git's own todo. The
//!   lines count as todo lines: `msgnum` and `end` include them.

use std::{collections::HashMap, ffi::OsString, fmt, fs, io, path::Path};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{
    full_oid, is_full_oid, line, lossy,
    ongoing::{self, Operation, Progress},
    optional,
    ref_ops::{RefError, Start, branch_exists, check_name, create_branch},
    run_git, run_git_with_env_any,
    sync_ops::{self, Autostash},
};

/// The commands whose names a failure of this module reports, without an
/// object id or a path in them: those belong in what Git said.
const REBASE_COMMAND: &str =
    "git rebase -i [--root] [--onto <onto>] [--update-refs] [--autostash] -- <base> [<branch>]";
const REF_COMMAND: &str = "git rev-parse --verify --quiet <ref>^{commit}";
const COUNT_COMMAND: &str = "git rev-list --count <onto>..<tip>";

const LOG_FORMAT: &str = "--format=%H%x00%h%x00%s%x00%T%x00%P";
/// The body of each commit of a range: the id, then `%b`, records apart.
const BODIES_FORMAT: &str = "--format=format:%H%x00%b%x1e";
const REFS_FORMAT: &str = "--format=%(objectname)%00%(*objectname)%00%(refname)";
const TREES_FORMAT: &str = "--format=%H%x00%T";

/// The names of the two helper scripts inside the helper directory.
const TODO_SCRIPT: &str = "rebase-todo.sh";
const MESSAGE_SCRIPT: &str = "rebase-message.sh";
/// Where the rewritten messages wait, inside the helper directory.
const MESSAGES_DIR: &str = "messages";
/// The delimiter of the todo heredoc; a subject starting with it is left out
/// of the todo, since it would end the heredoc early.
const MARKER: &str = "PITUI_TODO";

const MAX_SAID_LINES: usize = 200;
const MAX_SAID_BYTES: usize = 16 * 1024;

/// What a line of the todo does with its commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TodoVerb {
    Pick,
    Edit,
    Reword,
    Squash,
    Fixup,
    Drop,
}

impl TodoVerb {
    /// The word of Git's todo.
    pub fn word(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Edit => "edit",
            Self::Reword => "reword",
            Self::Squash => "squash",
            Self::Fixup => "fixup",
            Self::Drop => "drop",
        }
    }

    /// The word as a button names it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pick => "Pick",
            Self::Edit => "Edit",
            Self::Reword => "Reword",
            Self::Squash => "Squash",
            Self::Fixup => "Fixup",
            Self::Drop => "Drop",
        }
    }

    /// Whether the commit's changes fold into the commit before it, leaving
    /// no commit of its own.
    pub fn folds(self) -> bool {
        matches!(self, Self::Squash | Self::Fixup)
    }

    /// Whether Git opens an editor for the message: a reword writes a new one
    /// and a squash lets the combined one be edited; a fixup throws its
    /// message away, and a pick or an edit keeps the commit's own.
    pub fn asks_message(self) -> bool {
        matches!(self, Self::Reword | Self::Squash)
    }
}

/// One commit of the todo, as the plan lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TodoCommit {
    pub oid: CommitHash,
    /// Abbreviated the way Git abbreviates it here.
    pub short: String,
    pub subject: String,
    /// The message under the subject, as `%b` gives it; a reword that takes
    /// only a new subject keeps it under the new one.
    pub body: String,
    /// Whether a remote-tracking ref reaches the commit: pushed somewhere.
    pub published: bool,
    /// The refs pointing at it, as Git decorates a commit: `main`,
    /// `origin/main`, `tag: v1`.
    pub refs: Vec<String>,
}

/// Where the commits to rebase begin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Base {
    /// The upstream of the branch: the commits after `origin/main`.
    Upstream,
    /// The commits after one commit.
    Commit(CommitHash),
    /// Every commit of the branch, its root included.
    Root,
}

/// What to plan: a branch by short name, or `None` for whatever `HEAD` names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanRequest {
    pub branch: Option<String>,
    pub base: Base,
}

/// What an interactive rebase would do, read before the todo is edited.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TodoPlan {
    /// The branch being rebased by its short name, `None` while `HEAD` is
    /// detached.
    pub branch: Option<String>,
    /// The commit the commits to rebase come after; `None` for a root
    /// rebase, which replays every commit.
    pub base: Option<CommitHash>,
    /// The commit Git replays onto unless told otherwise: the base, `None`
    /// for a root rebase.
    pub onto: Option<CommitHash>,
    /// The base as the person sees it: `origin/main`, or the abbreviated id of
    /// the commit; empty for a root rebase.
    pub onto_name: String,
    /// The commits to rebase, oldest first; merge commits are never among
    /// them, since a plan that finds one is refused.
    pub commits: Vec<TodoCommit>,
    /// Other local branches pointing at a commit of the range, oldest branch
    /// name first; `--update-refs` moves the ones whose commit stays.
    pub dependents: Vec<String>,
    /// The tip of the branch when the plan was made; a run refuses a branch
    /// that moved since.
    pub tip: CommitHash,
}

/// Why there is no plan, or no rebase.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TodoError {
    /// The request was refused before Git ran: the sentence says why.
    Options(String),
    /// The request names no commit or no branch: Git's words for it.
    Unknown(String),
    /// Git ran and refused, and nothing moved; the command and what Git said.
    Refused { command: String, stderr: String },
    /// Git already has an operation in progress, so no rebase can start; the
    /// sentence says what Git has in progress.
    Busy(String),
    /// The branch has no upstream configured, so there is no base to rebase
    /// onto; `HEAD` while detached never has one.
    NoUpstream { branch: String },
    /// The base is not an ancestor of the branch, so the commits to rebase
    /// would not be the ones after it.
    NotAncestor { base: String, branch: String },
    /// The branch has no commit after the base.
    NothingToDo,
    /// Git's interactive rebase cannot replay merge commits as they are, and
    /// the range has some: abbreviation and subject of each.
    MergeCommits { commits: Vec<(String, String)> },
    /// The todo itself is not one Git could run; nothing ran.
    Problem(TodoProblem),
    /// The backup ref could not be created, so nothing was rebased: its name,
    /// and what Git said.
    Backup { name: String, stderr: String },
    /// Anything else Git failed at.
    Git(GitFailure),
}

impl fmt::Display for TodoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Options(reason) => write!(formatter, "{reason}"),
            Self::Unknown(reason) => write!(formatter, "{reason}"),
            Self::Refused { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Busy(reason) => write!(formatter, "{reason}"),
            Self::NoUpstream { branch } => write!(
                formatter,
                "{branch} has no upstream configured, so there is no base to rebase onto"
            ),
            Self::NotAncestor { base, branch } => write!(
                formatter,
                "{base} is not an ancestor of {branch}, so the commits to rebase are not the \
                 ones after it"
            ),
            Self::NothingToDo => write!(
                formatter,
                "The branch has no commit after the base, so there is nothing to rebase"
            ),
            Self::MergeCommits { commits } => {
                write!(
                    formatter,
                    "An interactive rebase cannot replay merge commits, and the range has {}: ",
                    commits.len()
                )?;
                let listed: Vec<String> = commits
                    .iter()
                    .map(|(short, subject)| format!("{short} {subject}"))
                    .collect();
                write!(formatter, "{}", listed.join("; "))
            }
            Self::Problem(problem) => write!(formatter, "{problem}"),
            Self::Backup { name, stderr } => write!(
                formatter,
                "The backup ref {name:?} could not be created, so nothing was rebased: {stderr}"
            ),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for TodoError {}

impl From<GitFailure> for TodoError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

impl From<TodoProblem> for TodoError {
    fn from(problem: TodoProblem) -> Self {
        Self::Problem(problem)
    }
}

/// One line of the todo: what to do with a commit, by its full id.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TodoStep {
    pub verb: TodoVerb,
    pub oid: CommitHash,
}

/// Why the todo is not one Git could run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TodoProblem {
    /// No step at all: Git would exit with "nothing to do".
    Empty,
    /// The step at `index` folds its commit into the one before it, and no
    /// kept commit comes before it: Git would stop on a commit with no
    /// message. `index` counts from 0.
    FirstFolds { index: usize },
    /// Every step drops its commit, which Git accepts — and resets the branch
    /// to its base, with nothing left of the dropped commits but the backup.
    AllDropped,
    /// The commit appears twice; Git would replay it twice.
    Duplicate { short: String },
    /// The step at `index` does not name a full commit id. `index` counts
    /// from 0.
    NotAnOid { index: usize },
    /// The step at `index` rewrites its message, and none was given for it.
    /// `index` counts from 0.
    MessageMissing { index: usize },
    /// More messages were given than steps that could take one.
    MessageExtra,
}

impl fmt::Display for TodoProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => {
                write!(
                    formatter,
                    "The todo has no steps, so nothing would be rebased"
                )
            }
            Self::FirstFolds { index } => write!(
                formatter,
                "Step {} folds its commit into the one before it, and no kept commit comes \
                 before it",
                index + 1
            ),
            Self::AllDropped => write!(
                formatter,
                "Every step drops its commit, which would reset the branch to its base; drop \
                 the commits some other way"
            ),
            Self::Duplicate { short } => {
                write!(
                    formatter,
                    "Commit {short} is listed twice, and Git would replay it twice"
                )
            }
            Self::NotAnOid { index } => {
                write!(
                    formatter,
                    "Step {} does not name a full commit id",
                    index + 1
                )
            }
            Self::MessageMissing { index } => write!(
                formatter,
                "Step {} rewrites its message, and no message was given for it",
                index + 1
            ),
            Self::MessageExtra => {
                write!(
                    formatter,
                    "More messages were given than steps that could take one"
                )
            }
        }
    }
}

impl std::error::Error for TodoProblem {}

/// The interactive rebase to run: a plan whose branch has not moved, the todo
/// made of its commits, and what Git should be asked for besides.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InteractiveRebase {
    pub plan: TodoPlan,
    /// Another commit to replay onto, by full id: `--onto`. `None` replays
    /// onto the plan's base.
    pub onto: Option<String>,
    pub steps: Vec<TodoStep>,
    /// The new messages, aligned with `steps`: the entry of a step that asks
    /// for one is its message, the others are ignored. Git asks in replay
    /// order, and the helper serves them in that order.
    pub messages: Vec<String>,
    /// `--update-refs`: the plan's dependents — branches pointing at a commit
    /// of the range — move with the commit they point at, the rebased branch
    /// excepted; every step has to be listed for that, a drop included.
    pub update_refs: bool,
    /// `--autostash`: uncommitted changes are stashed before and put back
    /// after, as [`Autostash`] reports.
    pub autostash: bool,
    /// The name of a backup branch to create at the plan's tip before
    /// anything runs.
    pub backup: Option<String>,
}

/// How the rebase ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RebaseOutcome {
    /// Git ran to the end: `rebuilt` commits stand after the base — the same
    /// commits, by the same ids, when the todo changed nothing and Git
    /// fast-forwarded.
    Finished { rebuilt: usize },
    /// Git stopped: at the original commit `at`, on todo line `step` of the
    /// todo (counting every line, dropped ones and the `update-ref` lines of a
    /// run with `--update-refs` included), with `remaining` lines after it and
    /// these paths unmerged — empty for an `edit`, where Git stops without a
    /// conflict. The rebase is in progress; continue, skip or abort it through
    /// `ongoing`.
    Stopped {
        at: CommitHash,
        step: usize,
        remaining: usize,
        conflicts: Vec<String>,
    },
}

/// What the run did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebaseTodoReport {
    /// The tip of the branch when the plan was made.
    pub from: CommitHash,
    /// The commit `HEAD` names now: the new tip, or where Git stopped.
    pub to: CommitHash,
    pub outcome: RebaseOutcome,
    /// The backup branch created before Git ran, when one was asked for; it
    /// exists whether or not Git went through with the rebase.
    pub backup: Option<String>,
    /// What Git printed that is worth showing, stdout first and then stderr,
    /// at most [`MAX_SAID_LINES`] lines and [`MAX_SAID_BYTES`] bytes.
    pub said: String,
    pub autostash: Autostash,
}

/// A group of steps that produced at most one commit: a step on its own, or
/// one followed by the folds into it, compared with what Git made of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckedGroup {
    /// The commits of the group, oldest first: one, or the ones folded into
    /// the first. A dropped group names the dropped commit.
    pub originals: Vec<CommitHash>,
    /// The verb of the group's first step.
    pub verb: TodoVerb,
    /// The subject the rebuilt commit was expected to have: the original's,
    /// or the first line of the message a reword or a squash in the group
    /// was given.
    pub expected_subject: String,
    /// The commit Git made of the group: `None` for a dropped commit, and
    /// for a group Git made no commit for when the counts do not match.
    pub actual: Option<CheckedCommit>,
}

/// A commit of the rebuilt history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckedCommit {
    pub oid: CommitHash,
    pub short: String,
    pub subject: String,
    pub parents: Vec<CommitHash>,
    /// Whether the commit's tree is the tree of the group's last original —
    /// the content after every folded change — which a pick, a reword, an
    /// edit and a fold all preserve and a reorder does not. `false` when
    /// there is nothing to compare.
    pub same_tree_as_first: bool,
    /// The paths whose content differs between that tree and this commit's;
    /// empty when they are the same.
    pub differing_paths: Vec<String>,
}

/// A branch that pointed at a commit of the range when the plan was made, and
/// where it points now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Dependent {
    pub name: String,
    /// The commit of the range it pointed at; `None` when the plan no longer
    /// names it.
    pub from: Option<CommitHash>,
    /// What it points at now; `None` when the branch is gone.
    pub to: Option<CommitHash>,
}

/// What Git made of the todo, read from the repository after the run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TodoCheck {
    /// The groups of the todo with the commit each became, in todo order.
    pub groups: Vec<CheckedGroup>,
    /// Whether the commits Git rebuilt are as many as the groups that make
    /// one.
    pub count_matches: bool,
    /// Whether every rebuilt commit has the one parent before it — the base
    /// for the first, or none for the first of a root rebase.
    pub parents_linear: bool,
    /// The plan's dependents and where they point now.
    pub dependents: Vec<Dependent>,
}

/// Plans the interactive rebase of `request`: the branch and its tip, the
/// base and its name, the commits after it oldest first, and the branches
/// pointing into the range.
///
/// A branch is named by its short name and has to exist; `None` means whatever
/// `HEAD` names, detached or not. The base has to be an ancestor of the tip,
/// since Git would otherwise replay the commits after their merge base and the
/// plan would list the wrong ones; an upstream is read from the branch's
/// configuration, which a detached `HEAD` does not have. A range with a merge
/// commit is refused: Git's interactive rebase flattens it without
/// `--rebase-merges`, which is not this client's todo to make. Every id is
/// read from Git, nothing is derived from the request beyond the names.
pub fn plan(root: &Path, request: &PlanRequest) -> Result<TodoPlan, TodoError> {
    let subject = subject(root, request)?;
    let (base, onto_name) = base(root, &subject, &request.base)?;
    if let Some(base) = &base
        && !is_ancestor(root, base, &subject.tip)?
    {
        return Err(TodoError::NotAncestor {
            base: onto_name.clone(),
            branch: subject.label(),
        });
    }
    let range = range(base.as_ref(), &subject.tip);
    let listed = history(root, &range)?;
    if listed.is_empty() {
        return Err(TodoError::NothingToDo);
    }
    let merges: Vec<(String, String)> = listed
        .iter()
        .filter(|commit| commit.parents.len() > 1)
        .map(|commit| (commit.short.clone(), commit.subject.clone()))
        .collect();
    if !merges.is_empty() {
        return Err(TodoError::MergeCommits { commits: merges });
    }
    let unpublished = unpublished(root, &range)?;
    let refs = refs(root)?;
    let bodies = bodies(root, &range)?;
    let commits: Vec<TodoCommit> = listed
        .into_iter()
        .map(|commit| TodoCommit {
            published: !unpublished.contains(&commit.oid.0),
            refs: refs
                .pointing
                .get(&commit.oid.0)
                .cloned()
                .unwrap_or_default(),
            body: bodies.get(&commit.oid.0).cloned().unwrap_or_default(),
            oid: commit.oid,
            short: commit.short,
            subject: commit.subject,
        })
        .collect();
    let in_range: Vec<&str> = commits.iter().map(|commit| commit.oid.0.as_str()).collect();
    let dependents = refs
        .heads
        .iter()
        .filter(|(name, oid)| {
            Some(name.as_str()) != subject.name.as_deref() && in_range.contains(&oid.0.as_str())
        })
        .map(|(name, _)| name.clone())
        .collect();
    Ok(TodoPlan {
        branch: subject.name,
        onto: base.clone(),
        base,
        onto_name,
        commits,
        dependents,
        tip: subject.tip,
    })
}

/// Renders the todo Git will find in place of its own: one `<verb> <oid>` line
/// per step, full ids so nothing is ambiguous, and ` # <subject>` after a line
/// when `subjects` has a plain one for it — a subject with a control character
/// or starting with [`MARKER`] is left out, since the line is a comment for the
/// person and could end the heredoc early.
///
/// `subjects` and `messages` are aligned with `steps`. A message belongs to the
/// step that asks for one and has to say something; the rest are ignored, and
/// a message beyond the steps is a problem, since something wrote it for a
/// step that is not there. Everything here is refused before Git runs: Git
/// would run a todo of drops only, and reset the branch to its base.
pub fn write_todo(
    steps: &[TodoStep],
    subjects: &[String],
    messages: &[String],
) -> Result<String, TodoProblem> {
    check_todo(steps, messages)?;
    Ok(todo_text(steps, subjects, &[]))
}

/// Whether the todo is one Git could run; see [`write_todo`].
fn check_todo(steps: &[TodoStep], messages: &[String]) -> Result<(), TodoProblem> {
    if steps.is_empty() {
        return Err(TodoProblem::Empty);
    }
    // The first kept line has nothing to fold into; Git would stop there on a
    // commit with no message.
    if let Some(first) = steps.iter().position(|step| step.verb != TodoVerb::Drop)
        && steps[first].verb.folds()
    {
        return Err(TodoProblem::FirstFolds { index: first });
    }
    if steps.iter().all(|step| step.verb == TodoVerb::Drop) {
        return Err(TodoProblem::AllDropped);
    }
    let mut seen: Vec<&str> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        if !is_full_oid(&step.oid.0) {
            return Err(TodoProblem::NotAnOid { index });
        }
        if seen.contains(&step.oid.0.as_str()) {
            return Err(TodoProblem::Duplicate {
                short: step.oid.short().to_string(),
            });
        }
        seen.push(&step.oid.0);
        if step.verb.asks_message()
            && !messages
                .get(index)
                .is_some_and(|text| !text.trim().is_empty())
        {
            return Err(TodoProblem::MessageMissing { index });
        }
    }
    if messages.len() > steps.len() {
        return Err(TodoProblem::MessageExtra);
    }
    Ok(())
}

/// The todo as text: every step on its line, and after the step of a commit
/// that `updates` names, an `update-ref <ref>` line for each of its refs — the
/// lines Git itself writes for `--update-refs`, which set each ref to the
/// commit's position once the rebase is done.
fn todo_text(steps: &[TodoStep], subjects: &[String], updates: &[(&TodoStep, String)]) -> String {
    let mut todo = String::new();
    for (index, step) in steps.iter().enumerate() {
        todo.push_str(step.verb.word());
        todo.push(' ');
        todo.push_str(&step.oid.0);
        if let Some(subject) = subjects.get(index).filter(|subject| is_plain(subject)) {
            todo.push_str(" # ");
            todo.push_str(subject);
        }
        todo.push('\n');
        for (at, reference) in updates {
            if at.oid == step.oid {
                todo.push_str("update-ref ");
                todo.push_str(reference);
                todo.push('\n');
            }
        }
    }
    todo
}

/// The `update-ref` lines of a todo run with `--update-refs`: one per
/// dependent of the plan, after the step of the commit it points at — where
/// Git puts them in a todo of its own — so the ref ends up where that commit
/// does: the commit it was folded into, or the one before it when it was
/// dropped. A dependent whose commit the todo does not list has no place for
/// its line, so it is refused before Git runs; `check` reports where each
/// dependent ends up.
fn updates<'a>(
    plan: &TodoPlan,
    steps: &'a [TodoStep],
) -> Result<Vec<(&'a TodoStep, String)>, TodoError> {
    let mut lines = Vec::new();
    for name in &plan.dependents {
        let Some(commit) = plan
            .commits
            .iter()
            .find(|commit| commit.refs.iter().any(|shown| shown == name))
        else {
            continue;
        };
        let Some(step) = steps.iter().find(|step| step.oid == commit.oid) else {
            return Err(TodoError::Options(format!(
                "refs/heads/{name} points at a commit the todo does not list ({}), so \
                 --update-refs could not move it; list the commit, or drop it; no Git command \
                 was run",
                commit.short
            )));
        };
        lines.push((step, format!("refs/heads/{name}")));
    }
    Ok(lines)
}

/// Runs the interactive rebase: the branch has to be where the plan left it,
/// a backup branch is created at the tip before Git runs, the todo and the
/// messages reach Git through two helper scripts written into `helper_dir`,
/// and the outcome is read from the repository, never from an exit status.
///
/// The helpers are the only shell Git runs: `GIT_SEQUENCE_EDITOR` and
/// `GIT_EDITOR` name `sh '<script>'`, a path without a quote in it, and the
/// scripts contain the todo as a heredoc and serve the messages by counter.
/// `helper_dir` has to exist and to be absolute, since Git runs its editors
/// from the repository. An operation in progress, a moved branch, a bad todo
/// and a helper directory that is not there are refused before anything is
/// created.
pub fn run(
    root: &Path,
    request: &InteractiveRebase,
    helper_dir: &Path,
) -> Result<RebaseTodoReport, TodoError> {
    refuse_busy(root)?;
    let plan = &request.plan;
    let label = plan.branch.clone().unwrap_or_else(|| "HEAD".to_string());
    let reference = plan.branch.as_ref().map_or_else(
        || "HEAD".to_string(),
        |branch| format!("refs/heads/{branch}"),
    );
    let now = ref_head(root, &reference)?
        .ok_or_else(|| TodoError::Unknown(format!("Git has no commit for {label} anymore")))?;
    if now != plan.tip {
        return Err(TodoError::Refused {
            command: REBASE_COMMAND.to_string(),
            stderr: format!("{label} moved since the plan was made; plan again"),
        });
    }
    let onto = match request.onto.as_deref() {
        Some(text) => {
            if !is_full_oid(text) {
                return Err(TodoError::Options(format!(
                    "{text:?} is not a full commit id to replay onto, and this client hands Git \
                     nothing else; no Git command was run"
                )));
            }
            Some(commit_named(root, text)?)
        }
        None => plan.onto.clone(),
    };
    for (index, step) in request.steps.iter().enumerate() {
        if !plan.commits.iter().any(|commit| commit.oid == step.oid) {
            return Err(TodoError::Options(format!(
                "Step {} names a commit the plan does not list; plan again; no Git command was run",
                index + 1
            )));
        }
    }
    let subjects: Vec<String> = request
        .steps
        .iter()
        .map(|step| {
            plan.commits
                .iter()
                .find(|commit| commit.oid == step.oid)
                .map_or_else(String::new, |commit| commit.subject.clone())
        })
        .collect();
    check_todo(&request.steps, &request.messages)?;
    // Git moves the dependents through `update-ref` lines of the todo, which
    // its own todo has and this one has to carry too.
    let updates = if request.update_refs {
        updates(plan, &request.steps)?
    } else {
        Vec::new()
    };
    let todo = todo_text(&request.steps, &subjects, &updates);
    // The helpers are written before the backup, so a helper directory that is
    // not there leaves no backup behind.
    let editors = write_helpers(helper_dir, &todo, &request.steps, &request.messages)?;
    let backup = match request.backup.as_deref().map(str::trim) {
        Some("") => {
            return Err(TodoError::Options(
                "The backup branch is named by a branch name, and this name is blank; no Git \
                 command was run"
                    .to_string(),
            ));
        }
        Some(name) => Some(create_backup(root, name, &plan.tip)?),
        None => None,
    };
    let mut args: Vec<OsString> = vec!["rebase".into(), "-i".into()];
    args.push(if request.autostash {
        "--autostash".into()
    } else {
        "--no-autostash".into()
    });
    args.push(if request.update_refs {
        "--update-refs".into()
    } else {
        "--no-update-refs".into()
    });
    if let Some(onto) = &onto
        && request.onto.is_some()
    {
        args.push("--onto".into());
        args.push(onto.0.clone().into());
    }
    match &plan.base {
        // A root rebase names a branch, or nothing: a commit here would
        // detach HEAD.
        None => args.push("--root".into()),
        Some(base) => {
            args.push("--".into());
            args.push(base.0.clone().into());
        }
    }
    if let Some(branch) = &plan.branch
        && current_branch(root)?.as_deref() != Some(branch.as_str())
    {
        // The short name, which passed `git check-ref-format --branch` and
        // exists: Git checks the branch out to rebase it.
        args.push(branch.clone().into());
    }
    let sequence: OsString = editors.sequence.into();
    let editor: OsString = editors.editor.into();
    // Any exit status means Git ran to the end: a stopped rebase exits 0 for
    // an edit and 1 for a conflict, and the repository says which it is.
    let output = run_git_with_env_any(
        root,
        args,
        &[],
        &[("GIT_SEQUENCE_EDITOR", &sequence), ("GIT_EDITOR", &editor)],
    )?;
    let to = head(root)?
        .ok_or_else(|| GitFailure::new(REBASE_COMMAND, "HEAD names no commit after the rebase"))?;
    let lines = said_lines(&output.stdout, &output.stderr);
    let outcome = match ongoing::probe(root)? {
        Progress::Running(ongoing) => match &ongoing.operation {
            Operation::Rebase(rebase) => RebaseOutcome::Stopped {
                at: rebase
                    .stopped
                    .as_ref()
                    .map(|commit| commit.oid.clone())
                    .ok_or_else(|| stopped_without("the commit it stopped at"))?,
                step: rebase
                    .step
                    .map(|(done, _)| done)
                    .ok_or_else(|| stopped_without("the todo line it stopped on"))?,
                remaining: rebase.remaining,
                conflicts: ongoing
                    .conflicts
                    .iter()
                    .map(|conflict| conflict.path.to_string())
                    .collect(),
            },
            other => {
                return Err(GitFailure::new(
                    REBASE_COMMAND,
                    format!(
                        "after the rebase Git reports a {} in progress instead",
                        other.noun()
                    ),
                )
                .into());
            }
        },
        Progress::Unrecognized { detail } => {
            return Err(GitFailure::new(
                REBASE_COMMAND,
                format!("Git's in-progress state after the rebase is not recognised ({detail})"),
            )
            .into());
        }
        Progress::None => {
            if to == plan.tip
                && !lines
                    .iter()
                    .any(|line| line.contains("Successfully rebased"))
            {
                let stderr = words(&output.stdout, &output.stderr);
                return Err(TodoError::Refused {
                    command: REBASE_COMMAND.to_string(),
                    stderr: if stderr.is_empty() {
                        "Git said nothing about why it rebased nothing".to_string()
                    } else {
                        stderr
                    },
                });
            }
            let after = if request.onto.is_some() {
                onto.as_ref()
            } else {
                plan.base.as_ref()
            };
            RebaseOutcome::Finished {
                rebuilt: count(root, after, &to)?,
            }
        }
    };
    let mut report = RebaseTodoReport {
        from: plan.tip.clone(),
        to,
        outcome,
        backup,
        said: lines.join("\n"),
        autostash: sync_ops::autostash_from(&lines),
    };
    settle_autostash(root, &mut report)?;
    Ok(report)
}

/// Reads what Git made of the todo, for the rebase [`run`] finished: the
/// commits after `plan.base` on the first-parent line of `to`, oldest first,
/// are matched in order with the groups of the todo that make a commit — a
/// step on its own, or one with the folds after it; a dropped commit makes
/// none. For each, the subject expected and the one Git wrote, whether the
/// tree is the original's, and the paths that differ when it is not. The
/// dependents of the plan are read again. After a rebase onto another commit
/// with `--onto`, pass a plan whose `base` is that commit, or the commits
/// before it are read as rebuilt.
pub fn check(
    root: &Path,
    plan: &TodoPlan,
    steps: &[TodoStep],
    messages: &[String],
    to: &CommitHash,
) -> Result<TodoCheck, TodoError> {
    let to = commit_at(root, to)?;
    let rebuilt = history(root, &range(plan.base.as_ref(), &to))?;
    let groups = groups(plan, steps, messages);
    let originals: Vec<CommitHash> = groups
        .iter()
        .filter(|group| group.verb != TodoVerb::Drop)
        .filter_map(|group| group.originals.last().cloned())
        .collect();
    let trees = trees(root, &originals)?;
    let kept = originals.len();
    let count_matches = kept == rebuilt.len();
    let mut groups = groups;
    let mut next = 0usize;
    for group in &mut groups {
        if group.verb == TodoVerb::Drop {
            continue;
        }
        let Some(commit) = rebuilt.get(next) else {
            break;
        };
        next += 1;
        let original = group.originals.last().cloned();
        let same_tree_as_first = original
            .as_ref()
            .and_then(|oid| trees.get(&oid.0))
            .is_some_and(|tree| tree == &commit.tree);
        group.actual = Some(CheckedCommit {
            oid: commit.oid.clone(),
            short: commit.short.clone(),
            subject: commit.subject.clone(),
            parents: commit.parents.clone(),
            same_tree_as_first,
            differing_paths: if same_tree_as_first {
                Vec::new()
            } else {
                match &original {
                    Some(original) => differing_paths(root, original, &commit.oid)?,
                    None => Vec::new(),
                }
            },
        });
    }
    let parents_linear = rebuilt
        .iter()
        .enumerate()
        .all(|(index, commit)| match index {
            0 => match &plan.base {
                None => commit.parents.is_empty(),
                Some(_) => commit.parents.len() == 1,
            },
            _ => commit.parents.len() == 1 && commit.parents[0] == rebuilt[index - 1].oid,
        });
    let mut dependents = Vec::new();
    for name in &plan.dependents {
        let from = plan
            .commits
            .iter()
            .find(|commit| commit.refs.iter().any(|shown| shown == name))
            .map(|commit| commit.oid.clone());
        let now = ref_head(root, &format!("refs/heads/{name}"))?;
        dependents.push(Dependent {
            name: name.clone(),
            from,
            to: now,
        });
    }
    Ok(TodoCheck {
        groups,
        count_matches,
        parents_linear,
        dependents,
    })
}

/// The branch to rebase and its tip: a branch named by its short name — not
/// blank, not an option, not a full ref name, which Git would detach `HEAD`
/// to — and one Git has; or whatever `HEAD` names, detached or not.
struct Subject {
    name: Option<String>,
    tip: CommitHash,
}

impl Subject {
    fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| "HEAD".to_string())
    }
}

fn subject(root: &Path, request: &PlanRequest) -> Result<Subject, TodoError> {
    if let Some(branch) = request.branch.as_deref() {
        if branch.trim().is_empty() {
            return Err(TodoError::Options(
                "The branch to rebase is named by a branch name, and this name is blank; no Git \
                 command was run"
                    .to_string(),
            ));
        }
        if branch.starts_with('-') {
            return Err(TodoError::Options(format!(
                "{branch:?} starts with `-`, so it is not a branch name this client hands to Git; \
                 no Git command was run"
            )));
        }
        if branch.starts_with("refs/") {
            return Err(TodoError::Options(format!(
                "{branch:?} is a full ref name, and Git would detach HEAD to rebase it; name the \
                 branch by its short name instead; no Git command was run"
            )));
        }
        check_name(root, branch)
            .map_err(|error| TodoError::Options(format!("{branch:?}: {error}")))?;
        if !branch_exists(root, branch)? {
            return Err(TodoError::Unknown(format!(
                "Git has no branch called {branch:?} in this repository; nothing was run"
            )));
        }
        let tip = ref_head(root, &format!("refs/heads/{branch}"))?
            .ok_or_else(|| TodoError::Unknown(format!("Git has no commit for {branch:?}")))?;
        return Ok(Subject {
            name: Some(branch.to_string()),
            tip,
        });
    }
    let name = current_branch(root)?;
    let tip = head(root)?.ok_or_else(|| {
        TodoError::Options(
            "The current branch has no commit yet, so there is nothing to rebase; no Git command \
             was run"
                .to_string(),
        )
    })?;
    Ok(Subject { name, tip })
}

/// The base of the rebase and its name: the upstream of the branch as Git
/// abbreviates it, a commit by its id, or nothing for the root.
fn base(
    root: &Path,
    subject: &Subject,
    base: &Base,
) -> Result<(Option<CommitHash>, String), TodoError> {
    match base {
        Base::Root => Ok((None, String::new())),
        Base::Commit(oid) => {
            if !is_full_oid(&oid.0) {
                return Err(TodoError::Options(format!(
                    "{:?} is not a full commit id for the base, and this client hands Git nothing \
                     else; no Git command was run",
                    oid.0
                )));
            }
            let commit = commit_named(root, &oid.0)?;
            Ok((Some(commit), oid.short().to_string()))
        }
        Base::Upstream => {
            let Some(branch) = &subject.name else {
                return Err(TodoError::NoUpstream {
                    branch: "HEAD".to_string(),
                });
            };
            // Exit 128 is Git dying on a branch with no upstream configured.
            let output = run_git(
                root,
                [
                    "rev-parse",
                    "--abbrev-ref",
                    &format!("{branch}@{{upstream}}"),
                ],
                &[0, 128],
                &[],
            )?;
            let upstream = line(&output.stdout);
            if !output.status.success() || upstream.is_empty() {
                return Err(TodoError::NoUpstream {
                    branch: branch.clone(),
                });
            }
            let commit = commit_named(root, &upstream)?;
            Ok((Some(commit), upstream))
        }
    }
}

/// `base..tip` as Git takes it, or `tip` alone for a root rebase: every
/// commit reachable from it.
fn range(base: Option<&CommitHash>, tip: &CommitHash) -> String {
    match base {
        Some(base) => format!("{}..{}", base.0, tip.0),
        None => tip.0.clone(),
    }
}

/// Whether `base` is an ancestor of `tip`: Git exits 1 when it is not.
fn is_ancestor(root: &Path, base: &CommitHash, tip: &CommitHash) -> Result<bool, TodoError> {
    let output = run_git(
        root,
        ["merge-base", "--is-ancestor", &base.0, &tip.0],
        &[0, 1],
        &[],
    )?;
    Ok(output.status.success())
}

/// A commit as `git log` describes it.
struct LogCommit {
    oid: CommitHash,
    short: String,
    subject: String,
    tree: String,
    parents: Vec<CommitHash>,
}

/// The commits of `range` oldest first, by the first parent.
fn history(root: &Path, range: &str) -> Result<Vec<LogCommit>, TodoError> {
    let output = run_git(
        root,
        ["log", "--reverse", "--first-parent", LOG_FORMAT, range],
        &[0],
        &[],
    )?;
    Ok(parse_log(&output.stdout))
}

fn parse_log(bytes: &[u8]) -> Vec<LogCommit> {
    let mut commits = Vec::new();
    for record in bytes.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = record.split(|byte| *byte == 0).collect();
        if fields.len() < 5 {
            continue;
        }
        commits.push(LogCommit {
            oid: CommitHash(lossy(fields[0])),
            short: lossy(fields[1]),
            subject: lossy(fields[2]),
            tree: lossy(fields[3]),
            parents: lossy(fields[4])
                .split_whitespace()
                .filter(|word| is_full_oid(word))
                .map(|word| CommitHash(word.to_string()))
                .collect(),
        });
    }
    commits
}

/// The body of every commit of `range`, by full id; a body Git gives with
/// its last line break, which is kept as it is.
fn bodies(root: &Path, range: &str) -> Result<HashMap<String, String>, TodoError> {
    let output = run_git(
        root,
        ["log", "--reverse", "--first-parent", BODIES_FORMAT, range],
        &[0],
        &[],
    )?;
    Ok(parse_bodies(&output.stdout))
}

/// `%H%x00%b%x1e` records: a body may hold line breaks, so the record separator
/// is what splits them, and the line break `git log` puts between records is
/// not part of either.
fn parse_bodies(bytes: &[u8]) -> HashMap<String, String> {
    let mut bodies = HashMap::new();
    for record in bytes.split(|byte| *byte == 0x1e) {
        let record = String::from_utf8_lossy(record);
        let record = record.trim_matches('\n');
        if record.is_empty() {
            continue;
        }
        let (oid, body) = match record.split_once('\0') {
            Some(pair) => pair,
            None => continue,
        };
        if is_full_oid(oid) {
            bodies.insert(oid.to_string(), body.to_string());
        }
    }
    bodies
}

/// The commits of `range` no remote-tracking ref reaches: the unpublished.
fn unpublished(root: &Path, range: &str) -> Result<Vec<String>, TodoError> {
    let output = run_git(root, ["rev-list", range, "--not", "--remotes"], &[0], &[])?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| is_full_oid(line))
        .map(str::to_string)
        .collect())
}

/// Every ref pointing at a commit, for the plan's decorations and dependents.
#[derive(Default)]
struct Refs {
    pointing: HashMap<String, Vec<String>>,
    heads: Vec<(String, CommitHash)>,
}

fn refs(root: &Path) -> Result<Refs, TodoError> {
    let output = run_git(
        root,
        [
            "for-each-ref",
            REFS_FORMAT,
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
        &[0],
        &[],
    )?;
    Ok(parse_refs(&output.stdout))
}

fn parse_refs(bytes: &[u8]) -> Refs {
    let mut refs = Refs::default();
    for record in bytes.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = record.split(|byte| *byte == 0).collect();
        if fields.len() < 3 {
            continue;
        }
        // An annotated tag points at a tag object; the commit it names is the
        // peeled one.
        let peeled = lossy(fields[1]);
        let oid = if peeled.is_empty() {
            lossy(fields[0])
        } else {
            peeled
        };
        let name = lossy(fields[2]);
        let shown = if let Some(tag) = name.strip_prefix("refs/tags/") {
            format!("tag: {tag}")
        } else if let Some(head) = name.strip_prefix("refs/heads/") {
            refs.heads.push((head.to_string(), CommitHash(oid.clone())));
            head.to_string()
        } else if let Some(remote) = name.strip_prefix("refs/remotes/") {
            remote.to_string()
        } else {
            continue;
        };
        refs.pointing.entry(oid).or_default().push(shown);
    }
    refs
}

/// A subject that can go into a comment line: no control character, and not
/// the heredoc marker, which would end the todo early.
fn is_plain(subject: &str) -> bool {
    !subject.is_empty() && !subject.chars().any(char::is_control) && !subject.starts_with(MARKER)
}

/// The steps of the todo as Git groups them: a step on its own, or one with
/// the folds after it — which skip over dropped commits to fold into the
/// last kept one, exactly as Git does. The subject expected of each group is
/// the original's, or the first line of the last message a reword or a
/// squash in it was given.
struct Group {
    verb: TodoVerb,
    originals: Vec<CommitHash>,
    expected_subject: String,
}

fn groups(plan: &TodoPlan, steps: &[TodoStep], messages: &[String]) -> Vec<CheckedGroup> {
    let subject = |oid: &CommitHash| {
        plan.commits
            .iter()
            .find(|commit| commit.oid == *oid)
            .map_or_else(String::new, |commit| commit.subject.clone())
    };
    let message = |index: usize| {
        messages
            .get(index)
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| text.lines().next())
            .map_or_else(String::new, |line| line.trim().to_string())
    };
    let mut groups: Vec<Group> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let fold = step.verb.folds() && groups.iter().any(|group| group.verb != TodoVerb::Drop);
        if fold {
            let group = groups
                .iter_mut()
                .rev()
                .find(|group| group.verb != TodoVerb::Drop)
                .expect("a kept group precedes every fold");
            group.originals.push(step.oid.clone());
            if step.verb.asks_message() {
                group.expected_subject = message(index);
            }
            continue;
        }
        groups.push(Group {
            verb: step.verb,
            originals: vec![step.oid.clone()],
            expected_subject: if step.verb.asks_message() {
                message(index)
            } else {
                subject(&step.oid)
            },
        });
    }
    groups
        .into_iter()
        .map(|group| CheckedGroup {
            originals: group.originals,
            verb: group.verb,
            expected_subject: group.expected_subject,
            actual: None,
        })
        .collect()
}

/// The trees of the commits named, by id, read in one call over stdin so a
/// long todo never meets a command line's length limit.
fn trees(root: &Path, oids: &[CommitHash]) -> Result<HashMap<String, String>, TodoError> {
    let mut trees = HashMap::new();
    if oids.is_empty() {
        return Ok(trees);
    }
    let input: Vec<u8> = oids
        .iter()
        .flat_map(|oid| format!("{}\n", oid.0).into_bytes())
        .collect();
    let output = run_git(
        root,
        ["rev-list", "--stdin", "--no-walk=unsorted", TREES_FORMAT],
        &[0],
        &input,
    )?;
    let mut lines = output.stdout.split(|byte| *byte == b'\n');
    while let (Some(header), Some(record)) = (lines.next(), lines.next()) {
        if !header.starts_with(b"commit ") {
            continue;
        }
        let fields: Vec<&[u8]> = record.split(|byte| *byte == 0).collect();
        if fields.len() < 2 {
            continue;
        }
        trees.insert(lossy(fields[0]), lossy(fields[1]));
    }
    Ok(trees)
}

/// The paths whose content differs between two commits; renames count as the
/// path removed and the path added.
fn differing_paths(
    root: &Path,
    original: &CommitHash,
    rebuilt: &CommitHash,
) -> Result<Vec<String>, TodoError> {
    let output = run_git(
        root,
        [
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            &original.0,
            &rebuilt.0,
        ],
        &[0],
        &[],
    )?;
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(lossy)
        .collect())
}

/// Creates the backup branch `name` at `tip`, before anything moves: the name
/// is validated and refused where a branch of that name exists, and a Git
/// that cannot make it stops the rebase.
fn create_backup(root: &Path, name: &str, tip: &CommitHash) -> Result<String, TodoError> {
    match check_name(root, name) {
        Ok(()) => {}
        Err(RefError::Git(failure)) => return Err(failure.into()),
        Err(error) => {
            return Err(TodoError::Options(format!(
                "{name:?} is not a branch name this client hands to Git: {error}; no Git command \
                 was run"
            )));
        }
    }
    if branch_exists(root, name)? {
        return Err(TodoError::Options(format!(
            "A branch called {name:?} exists already, so it cannot be the backup; nothing was \
             rebased"
        )));
    }
    // A branch at that commit, not at HEAD: nothing moves.
    create_branch(root, name, &Start::Commit(tip.clone()), false).map_err(|error| {
        TodoError::Backup {
            name: name.to_string(),
            stderr: error.to_string(),
        }
    })?;
    Ok(name.to_string())
}

/// Refuses to rebase over what Git already has: an operation in progress,
/// state files this client does not recognise, or unmerged paths with no
/// operation at all — `git rebase` would refuse the first two itself, but
/// after the backup was made and with words of its own.
fn refuse_busy(root: &Path) -> Result<(), TodoError> {
    match ongoing::probe(root)? {
        Progress::Running(ongoing) => Err(TodoError::Busy(format!(
            "Git has a {} in progress, so no rebase can start; continue or abort it first",
            ongoing.operation.noun()
        ))),
        Progress::Unrecognized { detail } => Err(TodoError::Busy(format!(
            "Git's in-progress state is not recognised ({detail}), so no rebase can start"
        ))),
        Progress::None => {
            let count = ongoing::conflicts(root)?.len();
            if count == 0 {
                return Ok(());
            }
            Err(TodoError::Busy(format!(
                "{count} {} still unmerged with no operation in progress, so no rebase can start; \
                 mark {} resolved first",
                if count == 1 { "path is" } else { "paths are" },
                if count == 1 { "it" } else { "them" }
            )))
        }
    }
}

fn stopped_without(what: &str) -> GitFailure {
    GitFailure::new(
        REBASE_COMMAND,
        format!("the rebase is in progress and Git recorded not {what}"),
    )
}

/// The two editor strings Git runs: `sh '<script>'` with the path of each
/// helper, single-quoted, so a space in the path changes nothing.
struct Editors {
    sequence: String,
    editor: String,
}

/// Writes the two helper scripts into `helper_dir` and the messages they
/// serve: the todo as a heredoc, and the messages of the steps that ask for
/// one as `messages/0001`, `messages/0002`, ... with `messages/next` reset to
/// the first — a previous run's messages are removed first, so a counter
/// left behind serves nothing.
fn write_helpers(
    helper_dir: &Path,
    todo: &str,
    steps: &[TodoStep],
    messages: &[String],
) -> Result<Editors, TodoError> {
    let shown = helper_dir.display().to_string();
    if !helper_dir.is_absolute() {
        return Err(TodoError::Options(format!(
            "The helper directory {shown:?} has to be absolute, since Git runs its editors from \
             the repository; no Git command was run"
        )));
    }
    if shown.contains('\'') || shown.contains('\n') {
        return Err(TodoError::Options(format!(
            "The helper directory {shown:?} has a quote in it, and the editor Git runs is \
             single-quoted; no Git command was run"
        )));
    }
    if !helper_dir.is_dir() {
        return Err(TodoError::Options(format!(
            "The helper directory {shown:?} does not exist; no Git command was run"
        )));
    }
    let written = |error: io::Error| {
        TodoError::Options(format!(
            "The helper scripts could not be written to {shown:?}: {error}; no Git command was run"
        ))
    };
    let messages_dir = helper_dir.join(MESSAGES_DIR);
    fs::create_dir_all(&messages_dir).map_err(written)?;
    for entry in fs::read_dir(&messages_dir).map_err(written)? {
        let entry = entry.map_err(written)?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "next" || name.chars().all(|character| character.is_ascii_digit()) {
            fs::remove_file(entry.path()).map_err(written)?;
        }
    }
    let mut served = 0usize;
    for (index, step) in steps.iter().enumerate() {
        if !step.verb.asks_message() {
            continue;
        }
        let Some(message) = messages.get(index) else {
            continue;
        };
        served += 1;
        fs::write(
            messages_dir.join(format!("{served:04}")),
            ensure_newline(message),
        )
        .map_err(written)?;
    }
    fs::write(messages_dir.join("next"), "1\n").map_err(written)?;
    let todo_script = format!(
        "#!/bin/sh\n\
         # Written by Pitui for one interactive rebase: the sequence editor Git runs\n\
         # with the path of the todo it prepared. The todo Pitui verified replaces it\n\
         # whole, because every line of it was decided before Git ran.\n\
         cat > \"$1\" <<'{MARKER}'\n\
         {todo}\
         {MARKER}\n"
    );
    let message_script = format!(
        "#!/bin/sh\n\
         # Written by Pitui for one interactive rebase: the editor Git runs for every\n\
         # `reword` and `squash`, with the path of the message file it prepared. The\n\
         # messages Pitui was asked for are {MESSAGES_DIR}/0001, {MESSAGES_DIR}/0002, ... next to\n\
         # this script, and `{MESSAGES_DIR}/next` names the next one: each call puts that\n\
         # message in the file and moves the counter on; once none is left, the file\n\
         # stays as Git wrote it. Shell builtins only, so the shell Git picks has\n\
         # every command it needs.\n\
         here=${{0%/*}}\n\
         next=\n\
         [ -f \"$here/{MESSAGES_DIR}/next\" ] && read -r next < \"$here/{MESSAGES_DIR}/next\"\n\
         case $next in\n\
         '' | *[!0-9]*) exit 0 ;;\n\
         esac\n\
         file=$(printf '%04d' \"$next\")\n\
         [ -f \"$here/{MESSAGES_DIR}/$file\" ] || exit 0\n\
         while IFS= read -r line; do\n\
         printf '%s\\n' \"$line\"\n\
         done < \"$here/{MESSAGES_DIR}/$file\" > \"$1\"\n\
         next=$((next + 1))\n\
         printf '%s\\n' \"$next\" > \"$here/{MESSAGES_DIR}/next\"\n\
         exit 0\n"
    );
    write_script(&helper_dir.join(TODO_SCRIPT), &todo_script).map_err(written)?;
    write_script(&helper_dir.join(MESSAGE_SCRIPT), &message_script).map_err(written)?;
    let directory = slash_path(helper_dir);
    Ok(Editors {
        sequence: format!("sh '{directory}/{TODO_SCRIPT}'"),
        editor: format!("sh '{directory}/{MESSAGE_SCRIPT}'"),
    })
}

/// A message as a file: ending in one newline, as the editor leaves it.
fn ensure_newline(message: &str) -> String {
    let mut text = message.trim_end_matches(['\n', '\r']).to_string();
    text.push('\n');
    text
}

fn write_script(path: &Path, text: &str) -> io::Result<()> {
    fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The path as Git's shell takes it: slashes on Windows, where a backslash
/// inside single quotes is literal to some shells and an escape to others.
#[cfg(windows)]
fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(not(windows))]
fn slash_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Puts a rebase's autostash report right once Git is done, as a merge's: a
/// rebase that stopped keeps the stashed changes until it is finished or
/// aborted, and one that finished either put them back or left the paths of
/// them unmerged.
fn settle_autostash(root: &Path, report: &mut RebaseTodoReport) -> Result<(), TodoError> {
    if report.autostash == Autostash::Applied || report.autostash == Autostash::Conflict {
        return Ok(());
    }
    if matches!(report.outcome, RebaseOutcome::Stopped { .. }) {
        if report.autostash != Autostash::NotNeeded {
            report.autostash = Autostash::Kept;
        }
        return Ok(());
    }
    if ongoing::conflicts(root)?.is_empty() {
        if report.autostash == Autostash::Kept {
            report.autostash = Autostash::Applied;
        }
    } else {
        report.autostash = Autostash::Conflict;
    }
    Ok(())
}

/// How many commits stand after `onto` on `tip`: every commit of `tip` for a
/// root rebase.
fn count(root: &Path, onto: Option<&CommitHash>, tip: &CommitHash) -> Result<usize, TodoError> {
    let output = run_git(root, ["rev-list", "--count", &range(onto, tip)], &[0], &[])?;
    line(&output.stdout)
        .trim()
        .parse()
        .map_err(|_| GitFailure::new(COUNT_COMMAND, "Git did not say a number").into())
}

/// The commit `HEAD` names, `None` while the current branch is unborn.
fn head(root: &Path) -> Result<Option<CommitHash>, TodoError> {
    ref_head(root, "HEAD")
}

/// The commit a ref names, `None` when there is no such ref.
fn ref_head(root: &Path, reference: &str) -> Result<Option<CommitHash>, TodoError> {
    Ok(
        optional(root, ["rev-parse", "--verify", "--quiet", reference])?
            .map(|oid| full_oid(REF_COMMAND, &oid))
            .transpose()?,
    )
}

/// The current branch's short name, `None` while `HEAD` is detached.
fn current_branch(root: &Path) -> Result<Option<String>, TodoError> {
    Ok(optional(
        root,
        ["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?)
}

/// The commit `text` names, as a full id; an error when it names none.
fn commit_named(root: &Path, text: &str) -> Result<CommitHash, TodoError> {
    optional(
        root,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{text}^{{commit}}"),
        ],
    )?
    .map(|oid| full_oid(REF_COMMAND, &oid))
    .transpose()?
    .ok_or_else(|| TodoError::Unknown(format!("Git has no commit {text:?}; nothing was run")))
}

/// A commit by full id, or Git's words for why there is none: an id that is
/// not a full one is refused before Git runs, since this client hands Git
/// nothing else.
fn commit_at(root: &Path, oid: &CommitHash) -> Result<CommitHash, TodoError> {
    if !is_full_oid(&oid.0) {
        return Err(TodoError::Options(format!(
            "{:?} is not a full commit id, and this client hands Git nothing else; no Git command \
             was run",
            oid.0
        )));
    }
    commit_named(root, &oid.0)
}

/// What Git printed that is worth showing, stdout first and then stderr, with
/// the carriage returns of its progress lines read as line ends: at most
/// [`MAX_SAID_LINES`] lines and [`MAX_SAID_BYTES`] bytes, and a count of what
/// was dropped.
fn said_lines(stdout: &[u8], stderr: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut dropped = 0usize;
    let mut bytes = 0usize;
    for stream in [stdout, stderr] {
        for line in String::from_utf8_lossy(stream)
            .split(['\n', '\r'])
            .map(str::trim_end)
            .filter(|line| !line.is_empty())
        {
            if lines.len() >= MAX_SAID_LINES || bytes + line.len() + 1 > MAX_SAID_BYTES {
                dropped += 1;
                continue;
            }
            bytes += line.len() + 1;
            lines.push(line.to_string());
        }
    }
    match dropped {
        0 => {}
        1 => lines.push("… and 1 more line".to_string()),
        _ => lines.push(format!("… and {dropped} more lines")),
    }
    lines
}

/// What Git printed on both streams, trimmed: stderr when it said anything,
/// as a refusal does, and stdout otherwise.
fn words(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    String::from_utf8_lossy(stdout).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(verb: TodoVerb, oid: &str) -> TodoStep {
        TodoStep {
            verb,
            oid: CommitHash(oid.to_string()),
        }
    }

    fn commit_of(oid: &str, subject: &str, refs: Vec<String>) -> TodoCommit {
        TodoCommit {
            body: String::new(),
            oid: CommitHash(oid.to_string()),
            short: oid[..8].to_string(),
            subject: subject.to_string(),
            published: false,
            refs,
        }
    }

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";

    #[test]
    fn every_verb_names_itself_the_way_git_and_a_button_do() {
        assert_eq!(TodoVerb::Pick.word(), "pick");
        assert_eq!(TodoVerb::Edit.word(), "edit");
        assert_eq!(TodoVerb::Reword.word(), "reword");
        assert_eq!(TodoVerb::Squash.word(), "squash");
        assert_eq!(TodoVerb::Fixup.word(), "fixup");
        assert_eq!(TodoVerb::Drop.word(), "drop");
        assert_eq!(TodoVerb::Fixup.label(), "Fixup");
        assert_eq!(
            [
                TodoVerb::Pick,
                TodoVerb::Edit,
                TodoVerb::Reword,
                TodoVerb::Squash,
                TodoVerb::Fixup,
                TodoVerb::Drop
            ]
            .map(TodoVerb::folds),
            [false, false, false, true, true, false]
        );
        assert_eq!(
            [
                TodoVerb::Pick,
                TodoVerb::Edit,
                TodoVerb::Reword,
                TodoVerb::Squash,
                TodoVerb::Fixup,
                TodoVerb::Drop
            ]
            .map(TodoVerb::asks_message),
            [false, false, true, true, false, false]
        );
    }

    #[test]
    fn a_todo_renders_full_ids_and_only_plain_subjects() {
        let steps = vec![step(TodoVerb::Pick, A), step(TodoVerb::Squash, B)];
        let subjects = vec!["add a".to_string(), "tab\there".to_string()];
        let messages = vec![String::new(), "folded\n\nbody".to_string()];
        let todo = write_todo(&steps, &subjects, &messages).unwrap();
        assert_eq!(todo, format!("pick {A} # add a\nsquash {B}\n"));
        let subjects = vec!["add a".to_string(), format!("{MARKER} sneaky")];
        let todo = write_todo(&steps, &subjects, &messages).unwrap();
        assert_eq!(todo, format!("pick {A} # add a\nsquash {B}\n"));
        let todo = write_todo(&steps, &[], &messages).unwrap();
        assert_eq!(todo, format!("pick {A}\nsquash {B}\n"));
    }

    #[test]
    fn update_ref_lines_follow_the_commit_their_ref_points_at() {
        let mut commits = vec![
            commit_of(A, "first", vec![]),
            commit_of(B, "second", vec!["topic".to_string()]),
            commit_of(C, "third", vec![]),
        ];
        commits[1].refs.push("origin/main".to_string());
        let plan = TodoPlan {
            branch: Some("main".to_string()),
            base: None,
            onto: None,
            onto_name: String::new(),
            commits,
            dependents: vec!["topic".to_string()],
            tip: CommitHash(C.into()),
        };
        let steps = vec![
            step(TodoVerb::Pick, A),
            step(TodoVerb::Drop, B),
            step(TodoVerb::Squash, C),
        ];
        let lines = updates(&plan, &steps).unwrap();
        let todo = todo_text(&steps, &[], &lines);
        assert_eq!(
            todo,
            format!("pick {A}\ndrop {B}\nupdate-ref refs/heads/topic\nsquash {C}\n")
        );
        // A dependent whose commit the todo does not list has no line.
        assert!(matches!(
            updates(&plan, &[step(TodoVerb::Pick, A)]),
            Err(TodoError::Options(_))
        ));
        // Without lines, nothing follows a step.
        assert_eq!(
            todo_text(&steps, &["first".to_string()], &[]),
            format!("pick {A} # first\ndrop {B}\nsquash {C}\n")
        );
    }

    #[test]
    fn every_problem_of_a_todo_is_found_before_git() {
        assert_eq!(write_todo(&[], &[], &[]), Err(TodoProblem::Empty));
        assert_eq!(
            write_todo(&[step(TodoVerb::Squash, A)], &[], &["x".to_string()]),
            Err(TodoProblem::FirstFolds { index: 0 })
        );
        assert_eq!(
            write_todo(
                &[step(TodoVerb::Drop, A), step(TodoVerb::Fixup, B)],
                &[],
                &[]
            ),
            Err(TodoProblem::FirstFolds { index: 1 })
        );
        assert_eq!(
            write_todo(
                &[step(TodoVerb::Drop, A), step(TodoVerb::Drop, B)],
                &[],
                &[]
            ),
            Err(TodoProblem::AllDropped)
        );
        assert_eq!(
            write_todo(
                &[step(TodoVerb::Pick, A), step(TodoVerb::Pick, A)],
                &[],
                &[]
            ),
            Err(TodoProblem::Duplicate {
                short: "11111111".into()
            })
        );
        assert_eq!(
            write_todo(&[step(TodoVerb::Pick, "abc")], &[], &[]),
            Err(TodoProblem::NotAnOid { index: 0 })
        );
        assert_eq!(
            write_todo(&[step(TodoVerb::Reword, A)], &[], &[]),
            Err(TodoProblem::MessageMissing { index: 0 })
        );
        assert_eq!(
            write_todo(&[step(TodoVerb::Reword, A)], &[], &["  ".to_string()]),
            Err(TodoProblem::MessageMissing { index: 0 })
        );
        assert_eq!(
            write_todo(
                &[step(TodoVerb::Pick, A)],
                &[],
                &[String::new(), "extra".to_string()]
            ),
            Err(TodoProblem::MessageExtra)
        );
        // A drop before a fold leaves the fold a commit to fold into.
        assert!(
            write_todo(
                &[
                    step(TodoVerb::Pick, A),
                    step(TodoVerb::Drop, B),
                    step(TodoVerb::Squash, C)
                ],
                &[],
                &["", "", "folded"].map(String::from)
            )
            .is_ok()
        );
    }

    #[test]
    fn a_log_record_is_read_field_by_field() {
        let record = format!("{A}\0a1b2c3d\0subject\0tree\0{B} {C}\n");
        let commits = parse_log(record.as_bytes());
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].oid.0, A);
        assert_eq!(commits[0].short, "a1b2c3d");
        assert_eq!(commits[0].subject, "subject");
        assert_eq!(commits[0].tree, "tree");
        assert_eq!(commits[0].parents.len(), 2);
        // An empty subject keeps its fields; a root has no parents.
        let commits = parse_log(format!("{A}\0a1b2c3d\0\0tree\0\n").as_bytes());
        assert_eq!(commits[0].subject, "");
        assert!(commits[0].parents.is_empty());
        assert!(parse_log(b"\nshort\n").is_empty());
        let bodies = parse_bodies(
            format!("{A}\0first line\n\nsecond line\n\x1e\n{B}\0\x1e\nnot an oid\0x\x1e")
                .as_bytes(),
        );
        assert_eq!(
            bodies.get(A).map(String::as_str),
            Some("first line\n\nsecond line")
        );
        assert_eq!(bodies.get(B).map(String::as_str), Some(""));
        assert_eq!(bodies.len(), 2);
    }

    #[test]
    fn refs_are_decorated_the_way_git_decorates_and_heads_kept_apart() {
        let record = format!(
            "{A}\0\0refs/heads/main\n{B}\0{C}\0refs/tags/v1\n{C}\0\0refs/remotes/origin/main\n{A}\0\0refs/remotes/origin/HEAD\n"
        );
        let refs = parse_refs(record.as_bytes());
        assert_eq!(
            refs.pointing.get(A).map(|names| names.as_slice()),
            Some(&["main".to_string(), "origin/HEAD".to_string()][..])
        );
        assert_eq!(refs.pointing.get(B), None);
        assert_eq!(
            refs.pointing.get(C).map(|names| names.as_slice()),
            Some(&["tag: v1".to_string(), "origin/main".to_string()][..])
        );
        assert_eq!(refs.heads, vec![("main".to_string(), CommitHash(A.into()))]);
    }

    #[test]
    fn said_keeps_the_first_lines_and_counts_the_rest() {
        let stdout = vec![b"line".to_vec(); 300].join(&b"\n"[..]);
        let lines = said_lines(&stdout, b"");
        assert_eq!(lines.len(), MAX_SAID_LINES + 1);
        assert_eq!(lines.last().unwrap(), "… and 100 more lines");
        assert_eq!(
            said_lines(b"Rebasing (1/2)\r", b"error: stopped\n"),
            vec!["Rebasing (1/2)".to_string(), "error: stopped".to_string()]
        );
        assert_eq!(words(b"out", b" err "), "err");
        assert_eq!(words(b" out ", b""), "out");
    }

    #[test]
    fn groups_fold_into_the_last_kept_commit() {
        let commit = |oid: &str, subject: &str| TodoCommit {
            body: String::new(),
            oid: CommitHash(oid.to_string()),
            short: oid[..8].to_string(),
            subject: subject.to_string(),
            published: false,
            refs: vec![],
        };
        let plan = TodoPlan {
            branch: None,
            base: None,
            onto: None,
            onto_name: String::new(),
            commits: vec![commit(A, "first"), commit(B, "second"), commit(C, "third")],
            dependents: vec![],
            tip: CommitHash(C.into()),
        };
        let steps = vec![
            step(TodoVerb::Pick, A),
            step(TodoVerb::Drop, B),
            step(TodoVerb::Fixup, C),
        ];
        let found = groups(&plan, &steps, &[]);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].verb, TodoVerb::Pick);
        assert_eq!(
            found[0].originals,
            vec![CommitHash(A.into()), CommitHash(C.into())]
        );
        assert_eq!(found[0].expected_subject, "first");
        assert_eq!(found[1].verb, TodoVerb::Drop);
        assert_eq!(found[1].originals, vec![CommitHash(B.into())]);
        // The last message a reword or a squash was given names the group.
        let steps = vec![
            step(TodoVerb::Reword, A),
            step(TodoVerb::Squash, B),
            step(TodoVerb::Fixup, C),
        ];
        let found = groups(
            &plan,
            &steps,
            &["renamed".into(), "folded\n\nbody".into(), String::new()],
        );
        assert_eq!(found[0].expected_subject, "folded");
        assert_eq!(found[0].originals.len(), 3);
        let found = groups(
            &plan,
            &[step(TodoVerb::Pick, A), step(TodoVerb::Fixup, B)],
            &[],
        );
        assert_eq!(found[0].expected_subject, "first");
    }

    #[test]
    fn a_message_file_ends_in_one_newline() {
        assert_eq!(ensure_newline("subject\n\n\n"), "subject\n");
        assert_eq!(ensure_newline("subject\r\n"), "subject\n");
        assert_eq!(ensure_newline("subject\n\nbody"), "subject\n\nbody\n");
    }

    #[test]
    fn a_plain_subject_has_no_control_character_and_is_not_the_marker() {
        assert!(is_plain("add a"));
        assert!(!is_plain(""));
        assert!(!is_plain("tab\there"));
        assert!(!is_plain("PITUI_TODO"));
        assert!(!is_plain("PITUI_TODO sneaky"));
        assert!(is_plain("PITUI_TOD"));
    }
}
