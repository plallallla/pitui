//! Operations Git left in progress in a worktree — a merge, a rebase, a
//! cherry-pick, a revert, `git am` or a bisect, whether started outside the
//! client or before it was reopened — read from the state files Git keeps.
//! With them come the unmerged paths of the index, classified the way Git
//! classifies them, and the continue, skip and abort commands Git offers for
//! that operation and no others.
//!
//! Nothing here starts an operation: [`probe`] and [`conflicts`] only read,
//! and [`execute`] runs the one command an [`Action`] names, for the operation
//! Git reports at that moment. Git never opens an editor from this boundary
//! (`GIT_EDITOR` is `:`), so a continue commits with the message Git prepared:
//! the merge message, the replayed commit's message, the patch's message.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use pitui_core::{CommitHash, GitPath};

use crate::GitFailure;

use super::{is_full_oid, lossy, optional, path_from_bytes, run, strip_newline};

/// Object id a ref points at — peeled, so an annotated tag counts for its
/// commit — then the short name.
const POINTS_AT_FORMAT: &str = "--format=%(if)%(*objectname)%(then)%(*objectname)%(else)%(objectname)%(end)%00%(refname:short)";
const DESCRIBE_FORMAT: &str = "--format=%H%x00%h%x00%s";

/// What Git has in progress in one worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Progress {
    /// No operation is in progress.
    None,
    Running(Ongoing),
    /// Git's state files are there, but not in a shape this client recognises.
    /// `detail` says what was found; nothing is run against such a repository
    /// until the user has sorted it out elsewhere.
    Unrecognized {
        detail: String,
    },
}

/// An operation in progress: what it is, what it stopped on, and the commands
/// Git offers for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Ongoing {
    pub operation: Operation,
    /// The unmerged paths of the index; empty once every conflict is resolved,
    /// whether or not Git lets the operation continue yet.
    pub conflicts: Vec<Conflict>,
    /// What stage 2 of the index stands for in this operation, named the way
    /// the step names it: the branch merged into, the branch rebased onto,
    /// `HEAD` while detached.
    pub ours: String,
    /// What stage 3 stands for: the branch merged in, the commit being
    /// replayed, the parent of the commit being reverted, the patch applied.
    pub theirs: String,
}

impl Ongoing {
    /// Whether Git offers `action` for this operation at all: a merge has
    /// nothing to skip, a bisect has nothing to continue.
    pub fn supports(&self, action: Action) -> bool {
        use Operation::*;
        matches!(
            (&self.operation, action),
            (Merge { .. }, Action::Continue | Action::Abort)
                | (
                    Rebase(_) | CherryPick { .. } | Revert { .. } | Apply { .. },
                    Action::Continue | Action::Skip | Action::Abort,
                )
                | (Bisect { .. }, Action::End)
        )
    }

    /// Whether [`execute`] would run `action` now: Git offers it, and for a
    /// continue every conflict is resolved, as Git itself insists.
    pub fn can(&self, action: Action) -> bool {
        self.supports(action) && (action != Action::Continue || self.conflicts.is_empty())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Operation {
    /// `git merge` stopped on conflicts; `incoming` is what was merged in.
    Merge { incoming: Commit },
    /// `git rebase`, by either backend. Kept behind a pointer because the
    /// three commits it names make it far larger than the other operations.
    Rebase(Box<Rebase>),
    /// `git cherry-pick` stopped on `commit`; `remaining` picks are queued
    /// after it.
    CherryPick { commit: Commit, remaining: usize },
    /// `git revert` stopped on `commit`; `remaining` reverts are queued after it.
    Revert { commit: Commit, remaining: usize },
    /// `git am` applying a patch whose subject is `subject`, at `step` of the
    /// mailbox.
    Apply {
        subject: Option<String>,
        step: Option<(usize, usize)>,
    },
    /// `git bisect` started from `started_from`, with `good` commits marked
    /// good and the last commit marked bad.
    Bisect {
        started_from: Option<String>,
        good: usize,
        bad: Option<Commit>,
    },
}

impl Operation {
    /// The operation as a sentence names it: "Git offers no skip during a
    /// merge".
    pub fn noun(&self) -> &'static str {
        match self {
            Self::Merge { .. } => "merge",
            Self::Rebase(_) => "rebase",
            Self::CherryPick { .. } => "cherry-pick",
            Self::Revert { .. } => "revert",
            Self::Apply { .. } => "patch application",
            Self::Bisect { .. } => "bisect",
        }
    }
}

/// A rebase in progress.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rebase {
    /// The branch being rebased, `None` while a detached `HEAD` is rebased.
    pub branch: Option<String>,
    /// The commit the commits are replayed onto.
    pub onto: Option<Commit>,
    /// Where the branch was when the rebase started; an abort returns to it.
    pub original: Option<Commit>,
    /// The commit whose application stopped, when Git records one.
    pub stopped: Option<Commit>,
    /// `(done, total)` counting the stopped commit as done.
    pub step: Option<(usize, usize)>,
    /// Commits queued after the stopped one.
    pub remaining: usize,
}

/// A commit an operation names, described for display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Commit {
    pub oid: CommitHash,
    /// Abbreviated the way Git abbreviates it here.
    pub short: String,
    pub subject: String,
    /// Short names of the branches and tags pointing at the commit, in Git's
    /// order; empty for a commit no ref names.
    pub refs: Vec<String>,
}

impl Commit {
    /// The commit as a strip names it when a ref stands for it: the first ref
    /// name, otherwise [`Commit::titled`].
    pub fn label(&self) -> String {
        self.refs.first().cloned().unwrap_or_else(|| self.titled())
    }

    /// `e96b2fd feat2`: the commit itself, whatever else points at it.
    pub fn titled(&self) -> String {
        format!("{} {}", self.short, self.subject)
    }
}

/// One unmerged path of the index.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conflict {
    pub path: GitPath,
    pub kind: ConflictKind,
    /// At least one side holds content Git calls binary, so the conflict is
    /// not one markers in a text editor can settle.
    pub binary: bool,
    /// The common ancestor (stage 1), absent when a side added the path.
    pub base: Option<Version>,
    /// The [`Ongoing::ours`] version (stage 2), absent when that side deleted it.
    pub ours: Option<Version>,
    /// The [`Ongoing::theirs`] version (stage 3), absent when that side deleted it.
    pub theirs: Option<Version>,
    /// Versions beyond the third, which an octopus merge leaves.
    pub extra_stages: usize,
}

/// How the three versions of a path relate, in Git's own terms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictKind {
    /// Both sides changed the file: `UU`.
    BothModified,
    /// Neither side had it and both added it: `AA`.
    AddedByBoth,
    /// Ours deleted it, theirs changed it: `DU`.
    DeletedByUs,
    /// Theirs deleted it, ours changed it: `UD`.
    DeletedByThem,
    /// Only ours has it: `AU`.
    AddedByUs,
    /// Only theirs has it: `UA`.
    AddedByThem,
    /// Both sides deleted it: `DD`.
    BothDeleted,
    /// A combination of stages Git does not document.
    Other,
}

impl ConflictKind {
    /// The two status letters Git's porcelain v2 prints for the path.
    pub fn letters(self) -> &'static str {
        match self {
            Self::BothModified => "UU",
            Self::AddedByBoth => "AA",
            Self::DeletedByUs => "DU",
            Self::DeletedByThem => "UD",
            Self::AddedByUs => "AU",
            Self::AddedByThem => "UA",
            Self::BothDeleted => "DD",
            Self::Other => "??",
        }
    }
}

/// One side's version of a conflicted path: the blob (or tree, for a
/// submodule) the index holds at that stage, and its mode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Version {
    pub oid: CommitHash,
    /// `100644`, `100755`, `120000` for a symlink or `160000` for a submodule.
    pub mode: String,
}

/// What the client may ask Git to do about an operation in progress.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Commit the resolution and go on: `--continue`.
    Continue,
    /// Drop the stopped commit or patch and go on: `--skip`.
    Skip,
    /// Undo the whole operation: `--abort`.
    Abort,
    /// Leave a bisect: `git bisect reset`.
    End,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Continue => "Continue",
            Self::Skip => "Skip",
            Self::Abort => "Abort",
            Self::End => "End bisect",
        }
    }
}

/// Why [`execute`] ran nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ActionError {
    /// No operation is in progress any more.
    NothingInProgress,
    /// Git's state files are not recognised; `detail` as [`Progress::Unrecognized`].
    Unrecognized { detail: String },
    /// Git has no such command for the operation, for example skipping a merge.
    Unsupported {
        action: Action,
        operation: &'static str,
    },
    /// Paths are still unmerged; Git refuses to continue while any remain.
    Unresolved { count: usize },
    /// Git ran and refused, or could not run; what it said.
    Git(GitFailure),
}

impl ActionError {
    /// The failure as the sentence a notice shows, the same text [`Display`]
    /// prints.
    pub fn message(&self) -> String {
        self.to_string()
    }
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NothingInProgress => {
                write!(formatter, "Nothing is in progress any more")
            }
            Self::Unrecognized { detail } => write!(
                formatter,
                "Git's in-progress state is not recognised ({detail}); nothing was run"
            ),
            Self::Unsupported { action, operation } => write!(
                formatter,
                "Git has no {} for a {}",
                action.name().to_lowercase(),
                operation
            ),
            Self::Unresolved { count } => write!(
                formatter,
                "{count} {} still unmerged; mark {} resolved before continuing",
                if *count == 1 { "path is" } else { "paths are" },
                if *count == 1 { "it" } else { "them" }
            ),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for ActionError {}

/// Reads what Git has in progress in the worktree at `root`: the state files
/// under the git-dir are the authority, so an operation started in a terminal
/// or left when the client was closed is recognised exactly like one Git
/// reports on its own. Unmerged paths come with it.
pub fn probe(root: &Path) -> Result<Progress, GitFailure> {
    let git_dir = git_dir(root)?;
    let state = State {
        root,
        git_dir: &git_dir,
    };
    if state.is_dir("rebase-merge") {
        return state.rebase(Backend::Merge);
    }
    if state.is_dir("rebase-apply") {
        return if state.is_file("rebase-apply/applying") {
            state.apply()
        } else {
            state.rebase(Backend::Apply)
        };
    }
    let merge = state.is_file("MERGE_HEAD");
    let pick = state.is_file("CHERRY_PICK_HEAD");
    let revert = state.is_file("REVERT_HEAD");
    if merge && (pick || revert) {
        return Ok(unrecognized(
            "MERGE_HEAD together with CHERRY_PICK_HEAD or REVERT_HEAD",
        ));
    }
    if pick && revert {
        return Ok(unrecognized("CHERRY_PICK_HEAD together with REVERT_HEAD"));
    }
    if merge {
        return state.merge();
    }
    if pick {
        return state.sequencer(Sequence::Pick);
    }
    if revert {
        return state.sequencer(Sequence::Revert);
    }
    if state.is_dir("sequencer") {
        return Ok(unrecognized(
            "a sequencer directory without a cherry-pick or revert",
        ));
    }
    if state.is_file("BISECT_LOG") {
        return state.bisect();
    }
    Ok(Progress::None)
}

/// The unmerged paths of the index of the worktree at `root`, whether or not
/// an operation is in progress: a conflicted `git stash pop` leaves conflicts
/// without any state to continue.
pub fn conflicts(root: &Path) -> Result<Vec<Conflict>, GitFailure> {
    let output = run(root, ["ls-files", "--unmerged", "--eol", "-z"])?;
    Ok(parse_conflicts(&output.stdout))
}

/// Runs the command `action` names, for the operation Git reports at this
/// moment: the state is read again first, so a strip drawn a moment earlier
/// cannot continue an operation that already ended or changed. Continuing or
/// skipping onto a step that conflicts is done as far as Git is concerned —
/// it stops there, and the next [`probe`] shows where. A refusal that leaves
/// the state as it was — a hook declining, paths still unmerged — is
/// [`ActionError::Git`] with what Git said.
pub fn execute(root: &Path, action: Action) -> Result<(), ActionError> {
    let ongoing = match probe(root).map_err(ActionError::Git)? {
        Progress::Running(ongoing) => ongoing,
        Progress::Unrecognized { detail } => return Err(ActionError::Unrecognized { detail }),
        Progress::None => return Err(ActionError::NothingInProgress),
    };
    if !ongoing.supports(action) {
        return Err(ActionError::Unsupported {
            action,
            operation: ongoing.operation.noun(),
        });
    }
    if action == Action::Continue && !ongoing.conflicts.is_empty() {
        return Err(ActionError::Unresolved {
            count: ongoing.conflicts.len(),
        });
    }
    let command: &[&str] = match (&ongoing.operation, action) {
        (Operation::Merge { .. }, Action::Continue) => &["merge", "--continue"],
        (Operation::Merge { .. }, Action::Abort) => &["merge", "--abort"],
        (Operation::Rebase(_), Action::Continue) => &["rebase", "--continue"],
        (Operation::Rebase(_), Action::Skip) => &["rebase", "--skip"],
        (Operation::Rebase(_), Action::Abort) => &["rebase", "--abort"],
        (Operation::CherryPick { .. }, Action::Continue) => &["cherry-pick", "--continue"],
        (Operation::CherryPick { .. }, Action::Skip) => &["cherry-pick", "--skip"],
        (Operation::CherryPick { .. }, Action::Abort) => &["cherry-pick", "--abort"],
        (Operation::Revert { .. }, Action::Continue) => &["revert", "--continue"],
        (Operation::Revert { .. }, Action::Skip) => &["revert", "--skip"],
        (Operation::Revert { .. }, Action::Abort) => &["revert", "--abort"],
        (Operation::Apply { .. }, Action::Continue) => &["am", "--continue"],
        (Operation::Apply { .. }, Action::Skip) => &["am", "--skip"],
        (Operation::Apply { .. }, Action::Abort) => &["am", "--abort"],
        (Operation::Bisect { .. }, Action::End) => &["bisect", "reset"],
        // `supports` admitted exactly these combinations.
        _ => return Err(ActionError::NothingInProgress),
    };
    let result = run(root, command);
    if result.is_ok() {
        return Ok(());
    }
    match probe(root) {
        Ok(Progress::Running(after)) if after != ongoing => Ok(()),
        _ => result.map(|_| ()).map_err(ActionError::Git),
    }
}

fn unrecognized(detail: &str) -> Progress {
    Progress::Unrecognized {
        detail: detail.to_string(),
    }
}

#[derive(Clone, Copy)]
enum Backend {
    Merge,
    Apply,
}

#[derive(Clone, Copy)]
enum Sequence {
    Pick,
    Revert,
}

/// The worktree and its git-dir, for reading state files.
struct State<'a> {
    root: &'a Path,
    git_dir: &'a Path,
}

impl State<'_> {
    fn path(&self, name: &str) -> PathBuf {
        self.git_dir.join(name)
    }

    fn is_file(&self, name: &str) -> bool {
        self.path(name).is_file()
    }

    fn is_dir(&self, name: &str) -> bool {
        self.path(name).is_dir()
    }

    fn merge(&self) -> Result<Progress, GitFailure> {
        let Some(incoming) = read_oid(&self.path("MERGE_HEAD")) else {
            return Ok(unrecognized("MERGE_HEAD names no commit"));
        };
        let commits = describe(self.root, std::slice::from_ref(&incoming))?;
        let Some(incoming) = commits.get(&incoming.0) else {
            return Ok(unrecognized("MERGE_HEAD names a commit Git cannot read"));
        };
        let ours = head_label(self.root)?;
        Ok(Progress::Running(Ongoing {
            theirs: incoming.label(),
            ours,
            conflicts: conflicts(self.root)?,
            operation: Operation::Merge {
                incoming: incoming.clone(),
            },
        }))
    }

    fn rebase(&self, backend: Backend) -> Result<Progress, GitFailure> {
        let dir = self.path(match backend {
            Backend::Merge => "rebase-merge",
            Backend::Apply => "rebase-apply",
        });
        let at = |name: &str| dir.join(name);
        let onto = read_oid(&at("onto"));
        let original = read_oid(&at("orig-head"));
        let branch =
            read_text(&at("head-name")).and_then(|name| short_branch(&name).map(String::from));
        let (step, stopped, remaining) = match backend {
            Backend::Merge => (
                read_number(&at("msgnum")).zip(read_number(&at("end"))),
                read_oid(&at("stopped-sha"))
                    .or_else(|| read_text(&at("done")).and_then(|done| last_pick_oid(&done))),
                read_text(&at("git-rebase-todo"))
                    .map(|todo| todo_count(&todo))
                    .unwrap_or(0),
            ),
            Backend::Apply => {
                let step = read_number(&at("next")).zip(read_number(&at("last")));
                let stopped = read_oid(&at("original-commit"));
                let remaining = step.map_or(0, |(next, last)| last.saturating_sub(next));
                (step, stopped, remaining)
            }
        };
        let commits = describe(
            self.root,
            &[onto.clone(), original.clone(), stopped.clone()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
        )?;
        let described = |oid: Option<CommitHash>| oid.and_then(|oid| commits.get(&oid.0).cloned());
        let rebase = Rebase {
            branch,
            onto: described(onto),
            original: described(original),
            stopped: described(stopped),
            step,
            remaining,
        };
        let ours = rebase
            .onto
            .as_ref()
            .map(Commit::label)
            .unwrap_or_else(|| "the new base".to_string());
        let theirs = rebase
            .stopped
            .as_ref()
            .map(Commit::titled)
            .unwrap_or_else(|| "the commit being replayed".to_string());
        Ok(Progress::Running(Ongoing {
            operation: Operation::Rebase(Box::new(rebase)),
            ours,
            theirs,
            conflicts: conflicts(self.root)?,
        }))
    }

    fn apply(&self) -> Result<Progress, GitFailure> {
        let dir = self.path("rebase-apply");
        // The message Git will commit is the whole patch subject; older Git
        // leaves only the `Subject:` header of the mail.
        let subject = read_text(&dir.join("final-commit"))
            .and_then(|text| text.lines().next().map(str::to_string))
            .or_else(|| {
                read_text(&dir.join("info")).and_then(|info| {
                    info.lines().find_map(|line| {
                        line.trim()
                            .strip_prefix("Subject:")
                            .map(|subject| subject.trim().to_string())
                    })
                })
            });
        let step = read_number(&dir.join("next")).zip(read_number(&dir.join("last")));
        Ok(Progress::Running(Ongoing {
            operation: Operation::Apply {
                subject: subject.clone(),
                step,
            },
            ours: head_label(self.root)?,
            theirs: subject.unwrap_or_else(|| "the patch".to_string()),
            conflicts: conflicts(self.root)?,
        }))
    }

    fn sequencer(&self, sequence: Sequence) -> Result<Progress, GitFailure> {
        let file = match sequence {
            Sequence::Pick => "CHERRY_PICK_HEAD",
            Sequence::Revert => "REVERT_HEAD",
        };
        let Some(oid) = read_oid(&self.path(file)) else {
            return Ok(unrecognized(&format!("{file} names no commit")));
        };
        let commits = describe(self.root, std::slice::from_ref(&oid))?;
        let Some(commit) = commits.get(&oid.0) else {
            return Ok(unrecognized(&format!(
                "{file} names a commit Git cannot read"
            )));
        };
        let remaining = read_text(&self.path("sequencer/todo"))
            .map(|todo| todo_count(&todo).saturating_sub(1))
            .unwrap_or(0);
        let theirs = match sequence {
            Sequence::Pick => commit.titled(),
            // Stage 3 of a revert conflict holds the parent's version.
            Sequence::Revert => format!("parent of {}", commit.titled()),
        };
        Ok(Progress::Running(Ongoing {
            ours: head_label(self.root)?,
            theirs,
            conflicts: conflicts(self.root)?,
            operation: match sequence {
                Sequence::Pick => Operation::CherryPick {
                    commit: commit.clone(),
                    remaining,
                },
                Sequence::Revert => Operation::Revert {
                    commit: commit.clone(),
                    remaining,
                },
            },
        }))
    }

    fn bisect(&self) -> Result<Progress, GitFailure> {
        let started_from = read_text(&self.path("BISECT_START"));
        let output = run(
            self.root,
            [
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/bisect/",
            ],
        )?;
        let mut good = 0;
        let mut bad: Option<CommitHash> = None;
        for record in output.stdout.split(|byte| *byte == b'\n') {
            if record.is_empty() {
                continue;
            }
            let Some((name, oid)) = split_once(record, 0) else {
                continue;
            };
            let name = lossy(name);
            let Some(name) = name.strip_prefix("refs/bisect/") else {
                continue;
            };
            let oid = CommitHash(lossy(oid));
            if name.starts_with("good-") || name.starts_with("old-") {
                good += 1;
            } else if name == "bad" || name.starts_with("new-") {
                bad = Some(oid);
            }
        }
        let commits = describe(self.root, &bad.iter().cloned().collect::<Vec<_>>())?;
        Ok(Progress::Running(Ongoing {
            operation: Operation::Bisect {
                started_from,
                good,
                bad: bad.and_then(|oid| commits.get(&oid.0).cloned()),
            },
            ours: String::new(),
            theirs: String::new(),
            conflicts: conflicts(self.root)?,
        }))
    }
}

/// The git-dir of the worktree at `root` as Git reports it: `.git` itself, or
/// the private directory of a linked worktree, which is where the state files
/// of an operation live.
fn git_dir(root: &Path) -> Result<PathBuf, GitFailure> {
    let output = run(root, ["rev-parse", "--git-dir"])?;
    let path = path_from_bytes(strip_newline(&output.stdout));
    Ok(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

/// A state file as text, trimmed; `None` when it cannot be read or is empty.
fn read_text(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn read_number(path: &Path) -> Option<usize> {
    read_text(path).and_then(|text| text.parse().ok())
}

/// A state file holding one full object id; anything else reads as absent.
fn read_oid(path: &Path) -> Option<CommitHash> {
    read_text(path).and_then(|text| is_full_oid(&text).then_some(CommitHash(text)))
}

/// `refs/heads/<name>` as the name alone; anything else (a detached rebase
/// writes `detached`) is `None`.
fn short_branch(head_name: &str) -> Option<&str> {
    head_name.strip_prefix("refs/heads/")
}

/// `HEAD` as a strip names the side it stands for: the current branch, or
/// `HEAD` while detached.
fn head_label(root: &Path) -> Result<String, GitFailure> {
    Ok(
        optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?
            .unwrap_or_else(|| "HEAD".to_string()),
    )
}

/// Describes each of `oids`: abbreviation, subject and the refs pointing at
/// it. A malformed id is left out; an id Git cannot read is an error, since
/// a state file naming a missing object is a broken state.
fn describe(root: &Path, oids: &[CommitHash]) -> Result<BTreeMap<String, Commit>, GitFailure> {
    let mut commits = BTreeMap::new();
    let oids: Vec<&str> = oids
        .iter()
        .map(|oid| oid.0.as_str())
        .filter(|oid| is_full_oid(oid))
        .collect();
    if oids.is_empty() {
        return Ok(commits);
    }
    let mut args: Vec<OsString> = vec![
        "log".into(),
        "--no-walk=unsorted".into(),
        DESCRIBE_FORMAT.into(),
    ];
    args.extend(oids.iter().map(OsString::from));
    let output = run(root, args)?;
    let mut pointing: HashMap<String, Vec<String>> = HashMap::new();
    let refs = run(
        root,
        [
            "for-each-ref",
            POINTS_AT_FORMAT,
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )?;
    for record in refs.stdout.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        if let Some((oid, name)) = split_once(record, 0) {
            pointing.entry(lossy(oid)).or_default().push(lossy(name));
        }
    }
    for record in output.stdout.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = record.split(|byte| *byte == 0).collect();
        if fields.len() < 3 {
            continue;
        }
        let oid = lossy(fields[0]);
        commits.insert(
            oid.clone(),
            Commit {
                oid: CommitHash(oid.clone()),
                short: lossy(fields[1]),
                subject: lossy(fields[2]),
                refs: pointing.remove(&oid).unwrap_or_default(),
            },
        );
    }
    Ok(commits)
}

/// Lines of a `git-rebase-todo` or sequencer `todo` that name a step: every
/// line that is neither blank nor a comment. A sequencer `todo` still names
/// the step it stopped on first; `git-rebase-todo` does not.
fn todo_count(todo: &str) -> usize {
    todo.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count()
}

/// The object id of the last `pick` of a `done` file, where Git without
/// `stopped-sha` records the commit that stopped.
fn last_pick_oid(done: &str) -> Option<CommitHash> {
    done.lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter(|word| is_full_oid(word))
        .map(|word| CommitHash(word.to_string()))
        .next_back()
}

fn split_once(bytes: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    bytes
        .iter()
        .position(|byte| *byte == separator)
        .map(|at| (&bytes[..at], &bytes[at + 1..]))
}

/// One path's stages, read from `git ls-files --unmerged --eol -z`.
#[derive(Default)]
struct Stages {
    path: Vec<u8>,
    base: Option<Version>,
    ours: Option<Version>,
    theirs: Option<Version>,
    extra: usize,
    binary: bool,
}

impl Stages {
    fn kind(&self) -> ConflictKind {
        match (
            self.base.is_some(),
            self.ours.is_some(),
            self.theirs.is_some(),
        ) {
            (true, true, true) => ConflictKind::BothModified,
            (false, true, true) => ConflictKind::AddedByBoth,
            (true, false, true) => ConflictKind::DeletedByUs,
            (true, true, false) => ConflictKind::DeletedByThem,
            (false, true, false) => ConflictKind::AddedByUs,
            (false, false, true) => ConflictKind::AddedByThem,
            (true, false, false) => ConflictKind::BothDeleted,
            (false, false, false) => ConflictKind::Other,
        }
    }

    fn into_conflict(self) -> Conflict {
        Conflict {
            kind: if self.extra == 0 {
                self.kind()
            } else {
                ConflictKind::Other
            },
            path: GitPath::from_bytes(self.path),
            binary: self.binary,
            base: self.base,
            ours: self.ours,
            theirs: self.theirs,
            extra_stages: self.extra,
        }
    }
}

/// Parses `git ls-files --unmerged --eol -z`: per stage a record
/// `<mode> <object> <stage>\t<eol info>\t<path>`, the stages of one path
/// next to each other. The eol info of a binary side reads `i/-text`.
fn parse_conflicts(bytes: &[u8]) -> Vec<Conflict> {
    let mut conflicts: Vec<Conflict> = Vec::new();
    let mut stages: Option<Stages> = None;
    for record in bytes.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some((head, rest)) = split_once(record, b'\t') else {
            continue;
        };
        let Some((eol, path)) = split_once(rest, b'\t') else {
            continue;
        };
        let mut fields = head
            .split(|byte| *byte == b' ')
            .filter(|field| !field.is_empty());
        let Some(mode) = fields.next() else {
            continue;
        };
        let Some(oid) = fields.next() else {
            continue;
        };
        let Some(stage) = fields
            .next()
            .and_then(|stage| std::str::from_utf8(stage).ok())
            .and_then(|stage| stage.parse::<u8>().ok())
        else {
            continue;
        };
        let version = Version {
            oid: CommitHash(lossy(oid)),
            mode: lossy(mode),
        };
        let binary = eol.starts_with(b"i/-text");
        let same_path = stages.as_ref().is_some_and(|stages| stages.path == path);
        if !same_path {
            if let Some(done) = stages.take() {
                conflicts.push(done.into_conflict());
            }
            stages = Some(Stages {
                path: path.to_vec(),
                ..Stages::default()
            });
        }
        let stages = stages.as_mut().expect("a stage was just started");
        stages.binary |= binary;
        match stage {
            1 => stages.base = Some(version),
            2 => stages.ours = Some(version),
            3 => stages.theirs = Some(version),
            _ => stages.extra += 1,
        }
    }
    if let Some(done) = stages.take() {
        conflicts.push(done.into_conflict());
    }
    conflicts
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "1111111111111111111111111111111111111111";
    const OURS: &str = "2222222222222222222222222222222222222222";
    const THEIRS: &str = "3333333333333333333333333333333333333333";

    fn record(stage: u8, oid: &str, eol: &str, path: &str) -> String {
        format!("100644 {oid} {stage}\t{eol}\t{path}\0")
    }

    const TEXT: &str = "i/lf    w/lf    attr/                 ";

    fn one(text: &str) -> Conflict {
        let conflicts = parse_conflicts(text.as_bytes());
        assert_eq!(conflicts.len(), 1);
        conflicts.into_iter().next().unwrap()
    }

    #[test]
    fn every_stage_of_a_path_joins_into_one_conflict() {
        let conflict = one(&format!(
            "{}{}{}",
            record(1, BASE, TEXT, "src/a b.txt"),
            record(2, OURS, TEXT, "src/a b.txt"),
            record(3, THEIRS, TEXT, "src/a b.txt")
        ));
        assert_eq!(conflict.path.as_str(), "src/a b.txt");
        assert_eq!(conflict.kind, ConflictKind::BothModified);
        assert!(!conflict.binary);
        assert_eq!(conflict.base.as_ref().map(|v| v.oid.0.as_str()), Some(BASE));
        assert_eq!(conflict.ours.as_ref().map(|v| v.oid.0.as_str()), Some(OURS));
        assert_eq!(
            conflict.theirs.as_ref().map(|v| v.oid.0.as_str()),
            Some(THEIRS)
        );
        assert_eq!(
            conflict.ours.as_ref().map(|v| v.mode.as_str()),
            Some("100644")
        );
        assert_eq!(conflict.extra_stages, 0);
    }

    #[test]
    fn the_stages_present_decide_the_kind() {
        let cases: [(&[u8], ConflictKind); 8] = [
            (&[1, 2, 3], ConflictKind::BothModified),
            (&[2, 3], ConflictKind::AddedByBoth),
            (&[1, 3], ConflictKind::DeletedByUs),
            (&[1, 2], ConflictKind::DeletedByThem),
            (&[2], ConflictKind::AddedByUs),
            (&[3], ConflictKind::AddedByThem),
            (&[1], ConflictKind::BothDeleted),
            (&[], ConflictKind::Other),
        ];
        for (stages, kind) in cases {
            let text: String = stages
                .iter()
                .map(|stage| record(*stage, OURS, TEXT, "f.txt"))
                .collect();
            if stages.is_empty() {
                assert!(parse_conflicts(text.as_bytes()).is_empty());
                continue;
            }
            assert_eq!(one(&text).kind, kind, "stages {stages:?}");
        }
        assert_eq!(ConflictKind::BothModified.letters(), "UU");
        assert_eq!(ConflictKind::DeletedByThem.letters(), "UD");
        assert_eq!(ConflictKind::Other.letters(), "??");
    }

    #[test]
    fn a_binary_side_marks_the_conflict_binary() {
        let binary = "i/-text w/-text attr/                 ";
        let conflict = one(&format!(
            "{}{}",
            record(2, OURS, binary, "b.bin"),
            record(3, THEIRS, TEXT, "b.bin")
        ));
        assert!(conflict.binary);
        assert_eq!(conflict.kind, ConflictKind::AddedByBoth);
        assert!(conflict.base.is_none());
    }

    #[test]
    fn paths_are_split_at_the_first_two_tabs_whatever_stages_come_in() {
        let conflict = one(&format!(
            "{}{}{}",
            record(3, THEIRS, TEXT, "with\ttab.txt"),
            record(2, OURS, TEXT, "with\ttab.txt"),
            record(1, BASE, TEXT, "with\ttab.txt")
        ));
        assert_eq!(conflict.path.as_str(), "with\ttab.txt");
        assert_eq!(conflict.kind, ConflictKind::BothModified);
        assert_eq!(conflict.base.as_ref().map(|v| v.oid.0.as_str()), Some(BASE));
    }

    #[test]
    fn stages_beyond_the_third_are_counted() {
        let conflict = one(&format!(
            "{}{}{}{}",
            record(1, BASE, TEXT, "f.txt"),
            record(2, OURS, TEXT, "f.txt"),
            record(3, THEIRS, TEXT, "f.txt"),
            record(4, BASE, TEXT, "f.txt")
        ));
        assert_eq!(conflict.extra_stages, 1);
        assert_eq!(conflict.kind, ConflictKind::Other);
    }

    #[test]
    fn paths_are_kept_apart_and_a_symlink_mode_is_kept() {
        let conflicts = parse_conflicts(
            format!(
                "{}{}",
                record(3, THEIRS, "i/      w/      attr/                 ", "link"),
                record(1, BASE, TEXT, "other.txt")
            )
            .as_bytes(),
        );
        assert_eq!(conflicts.len(), 2);
        assert_eq!(conflicts[0].path.as_str(), "link");
        assert_eq!(conflicts[0].kind, ConflictKind::AddedByThem);
        assert_eq!(conflicts[1].path.as_str(), "other.txt");
        assert_eq!(conflicts[1].kind, ConflictKind::BothDeleted);
    }

    #[test]
    fn records_without_the_three_fields_are_skipped() {
        assert!(parse_conflicts(b"garbage\0").is_empty());
        assert!(parse_conflicts(b"100644 abc\tx\0").is_empty());
        assert!(parse_conflicts(b"100644 abc x\ti/lf\tf.txt\0").is_empty());
    }

    #[test]
    fn todo_lines_count_what_git_will_still_do() {
        let todo = "pick e96b2fd # feat2\npick 0137798 # feat3\n\n# Rebase abc..def onto abc (3 commands)\n";
        assert_eq!(todo_count(todo), 2);
        assert_eq!(todo_count(""), 0);
    }

    #[test]
    fn the_last_pick_of_a_done_file_is_the_stopped_commit() {
        let done = format!("pick {BASE} # feat1\npick {OURS} # feat2\n");
        assert_eq!(
            last_pick_oid(&done).map(|oid| oid.0),
            Some(OURS.to_string())
        );
        assert_eq!(last_pick_oid("# nothing\n"), None);
    }

    #[test]
    fn the_error_names_the_action_the_operation_and_the_count() {
        assert_eq!(
            ActionError::Unsupported {
                action: Action::Skip,
                operation: "merge"
            }
            .message(),
            "Git has no skip for a merge"
        );
        assert_eq!(
            ActionError::Unresolved { count: 2 }.message(),
            "2 paths are still unmerged; mark them resolved before continuing"
        );
        assert_eq!(
            ActionError::Unresolved { count: 1 }.message(),
            "1 path is still unmerged; mark it resolved before continuing"
        );
        assert_eq!(
            ActionError::Unrecognized {
                detail: "MERGE_HEAD names no commit".to_string()
            }
            .message(),
            "Git's in-progress state is not recognised (MERGE_HEAD names no commit); nothing was run"
        );
        assert_eq!(
            ActionError::NothingInProgress.message(),
            "Nothing is in progress any more"
        );
        assert_eq!(
            ActionError::Git(GitFailure::new("git rebase --continue", "x")).message(),
            "git rebase --continue: x"
        );
    }

    #[test]
    fn supports_follows_git_s_own_commands() {
        let rebase = Ongoing {
            operation: Operation::Rebase(Box::new(Rebase {
                branch: None,
                onto: None,
                original: None,
                stopped: None,
                step: None,
                remaining: 0,
            })),
            conflicts: Vec::new(),
            ours: String::new(),
            theirs: String::new(),
        };
        for action in [Action::Continue, Action::Skip, Action::Abort] {
            assert!(rebase.supports(action));
            assert!(rebase.can(action));
        }
        assert!(!rebase.supports(Action::End));
        assert_eq!(rebase.operation.noun(), "rebase");

        let merge = Ongoing {
            operation: Operation::Merge {
                incoming: Commit {
                    oid: CommitHash(BASE.to_string()),
                    short: "1111111".to_string(),
                    subject: "base".to_string(),
                    refs: vec!["feature".to_string()],
                },
            },
            conflicts: Vec::new(),
            ours: "main".to_string(),
            theirs: "feature".to_string(),
        };
        assert!(merge.supports(Action::Continue));
        assert!(merge.supports(Action::Abort));
        assert!(!merge.supports(Action::Skip));

        let bisect = Ongoing {
            operation: Operation::Bisect {
                started_from: Some("main".to_string()),
                good: 3,
                bad: None,
            },
            conflicts: Vec::new(),
            ours: String::new(),
            theirs: String::new(),
        };
        assert!(bisect.supports(Action::End));
        assert!(!bisect.supports(Action::Continue));
        assert!(!bisect.supports(Action::Abort));
    }

    #[test]
    fn continuing_needs_every_conflict_resolved() {
        let mut ongoing = Ongoing {
            operation: Operation::Apply {
                subject: None,
                step: None,
            },
            conflicts: Vec::new(),
            ours: String::new(),
            theirs: String::new(),
        };
        assert!(ongoing.can(Action::Continue));
        ongoing.conflicts = vec![one(&record(2, OURS, TEXT, "f.txt"))];
        assert!(!ongoing.can(Action::Continue));
        assert!(ongoing.can(Action::Skip));
        assert!(ongoing.can(Action::Abort));
    }

    #[test]
    fn a_commit_is_named_by_its_ref_or_by_itself() {
        let commit = Commit {
            oid: CommitHash(BASE.to_string()),
            short: "e96b2fd".to_string(),
            subject: "feat2".to_string(),
            refs: vec!["main".to_string(), "origin/main".to_string()],
        };
        assert_eq!(commit.label(), "main");
        assert_eq!(commit.titled(), "e96b2fd feat2");
        let anonymous = Commit {
            refs: Vec::new(),
            ..commit
        };
        assert_eq!(anonymous.label(), "e96b2fd feat2");
    }
}
