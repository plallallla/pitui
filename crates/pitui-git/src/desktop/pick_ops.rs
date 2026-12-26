//! Cherry-picking and reverting — previewed, then run — over a sequence of
//! commits: the Git side of the history context menu.
//!
//! [`preview_pick`] and [`preview_revert`] change nothing. Each commit is tried
//! on its own against `HEAD` with `git merge-tree --write-tree --name-only`, so
//! the answer is a prediction in the plain sense, exactly as
//! [`super::merge_ops::preview_rebase`] predicts a rebase: a pick is the
//! three-way merge of `HEAD` and the commit over the commit's parent — the
//! [`PickRequest::mainline`] parent for a merge — and a revert is the three-way
//! merge of `HEAD` and that parent over the commit, since undoing a change is
//! applying its reverse. A commit that conflicts here may apply cleanly once the
//! commits before it are applied, and the other way round. Merge-tree's exit
//! status is read as Git documents it — 0 for a clean merge, 1 for conflicts —
//! and anything else, a root commit that has no parent to be tried against
//! included, leaves [`Step::unknown`] saying why: a prediction is never
//! invented.
//!
//! [`Step::already_there`] is read off the tree merge-tree made: when that is
//! `HEAD`'s own tree, the step would change nothing — a pick of a commit whose
//! change is in `HEAD` already, or a revert of a change that is out of `HEAD`
//! already. Git 2.54 treats the two differently, and neither is a success: an
//! empty pick stops the sequence, says `The previous cherry-pick is now empty`
//! and leaves `CHERRY_PICK_HEAD` plus the sequencer's todo, with nothing
//! unmerged — so a continue is refused there and a skip is what goes on — while
//! an empty revert changes nothing at all, says `nothing to commit, working tree
//! clean` and leaves no state file behind, so it comes back as
//! [`PickError::Refused`].
//!
//! [`cherry_pick`] and [`revert`] take no exit status for an answer, because Git
//! 2.54 does not keep the outcomes apart: a merge commit without `--mainline`
//! and local changes a pick would overwrite both exit 128 with `fatal:
//! cherry-pick failed`, a sequence that stops on a conflict exits 1, and an
//! empty revert exits 1 having done nothing. Both read the repository instead —
//! `HEAD` before and after, what [`super::ongoing::probe`] reports, the unmerged
//! paths of the index — and Git's words for the parts the repository does not
//! record. A stop is [`PickOutcome::Stopped`] with the commit it stopped on, how
//! many of the requested commits got a new commit before it and how many are
//! still queued, the latter read from the sequencer's todo; `HEAD` moving with
//! nothing left in progress is [`PickOutcome::Applied`]; `HEAD` as it was with
//! nothing in progress is a refusal with what Git said. Git refuses a sequence
//! that would overwrite local changes before applying anything, and when there
//! is more than one commit it leaves the sequencer's todo behind while writing
//! no `CHERRY_PICK_HEAD` — a state `probe` cannot name and the strip cannot
//! end — so the sequence is aborted here first and then reported as that
//! refusal, with `HEAD` and the index where they were.
//!
//! Every commit reaches Git as a full object id behind a `--`, in the order the
//! request lists them — the desktop lists them oldest first, and nothing here
//! reorders them, since Git picks in the order it is given and a commit that
//! builds on an earlier one conflicts with itself when it comes first. An
//! operation already in progress, and unmerged paths with no operation at all,
//! are refused before Git runs, because Git would only refuse them itself.

use std::{collections::HashMap, ffi::OsString, fmt, path::Path, process::Output};

use pitui_core::{CommitHash, GitPath};

use crate::GitFailure;

use super::{
    full_oid, is_full_oid, line, lossy,
    ongoing::{self, Operation, Progress},
    optional, run_git, run_git_any,
};

/// The commands whose names a failure of this module reports, without an
/// object id or a path in them: those belong in what Git said.
const PICK_COMMAND: &str = "git cherry-pick [-x] [--mainline <n>] -- <commit>...";
const REVERT_COMMAND: &str = "git revert --no-edit [--mainline <n>] -- <commit>...";
const VERIFY_COMMAND: &str = "git rev-parse --verify --quiet HEAD";
const TREE_COMMAND: &str = "git rev-parse --verify <commit>^{tree}";
const MERGE_TREE_COMMAND: &str =
    "git merge-tree --write-tree --name-only --merge-base=<commit> <commit> <commit>";
const COUNT_COMMAND: &str = "git rev-list --count <commit>..<commit>";

/// `--format` of the `git log --no-walk=unsorted` that describes commits: four
/// NUL-separated fields per commit.
const DESCRIBE_FORMAT: &str = "--format=%H%x00%P%x00%h%x00%s";

/// Lines of what Git said that a report keeps, and bytes of them: enough for
/// every `Auto-merging`, `CONFLICT` and hint line of a real sequence, short
/// enough for a notice.
const MAX_SAID_LINES: usize = 200;
const MAX_SAID_BYTES: usize = 16 * 1024;

/// What a cherry-pick is asked to do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PickRequest {
    /// The commits to apply, in the order given: the desktop lists them oldest
    /// first, and nothing here reorders them, because Git picks in the order it
    /// is given and a commit that builds on an earlier one conflicts with
    /// itself when it comes first.
    pub commits: Vec<CommitHash>,
    /// `-x`: the message of each new commit records, on a line of its own,
    /// where the change came from — `(cherry picked from commit <oid>)`.
    pub record_origin: bool,
    /// Which parent of a merge commit its changes are taken relative to,
    /// numbered from `1`. It has to be given when a commit of the request has
    /// more than one parent, and it is refused when none does.
    pub mainline: Option<usize>,
}

/// What a revert is asked to do. A revert records no origin, so it has no such
/// field: the message Git writes names the commit it undid already.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RevertRequest {
    /// The commits to undo, in the order given, oldest first like a pick's.
    pub commits: Vec<CommitHash>,
    /// Which parent of a merge commit the changes are undone against, numbered
    /// from `1`: the same rule as [`PickRequest::mainline`].
    pub mainline: Option<usize>,
}

/// One commit as a pick or a revert would apply it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Step {
    pub oid: CommitHash,
    /// Abbreviated the way Git abbreviates it here.
    pub short: String,
    pub subject: String,
    /// The paths that would stay conflicted, as far as `merge-tree` says.
    pub conflicts: Vec<GitPath>,
    /// Why not even a prediction could be made, when that is so: a root commit,
    /// which has no parent to be tried against, or Git's words.
    pub unknown: Option<String>,
    /// The step would change nothing: the tree `merge-tree` made is `HEAD`'s
    /// own tree. For a pick that means the commit's change is in `HEAD`
    /// already; for a revert that the change is out of `HEAD` already. Git
    /// stops an empty pick and refuses an empty revert, so this is worth
    /// showing before anything runs.
    pub already_there: bool,
}

/// What a pick or a revert would do, commit by commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PickPreview {
    /// One step per requested commit, in the request's order.
    pub steps: Vec<Step>,
    /// The branch the commits would land on, or `None` while `HEAD` is
    /// detached.
    pub branch: Option<String>,
}

/// What a pick or a revert did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PickOutcome {
    /// Every commit got a new commit on `HEAD`: `from` is where the branch was,
    /// `to` where it is now, and `applied` how many commits `<from>..<to>`
    /// names.
    Applied {
        from: CommitHash,
        to: CommitHash,
        applied: usize,
    },
    /// Git stopped the sequence on `at`, the commit it was applying when it
    /// stopped; `done` of the requested commits got a new commit before it and
    /// `remaining` are still queued after it, both read from the repository.
    /// `conflicts` is what is unmerged — empty when Git stopped on an empty
    /// pick, which is what a step marked [`Step::already_there`] becomes, and
    /// then the operation strip's skip is what goes on.
    Stopped {
        at: CommitHash,
        done: usize,
        remaining: usize,
        conflicts: Vec<GitPath>,
    },
}

/// What [`cherry_pick`] or [`revert`] did, and what Git said about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PickReport {
    /// Where `HEAD` was when the sequence ran.
    pub from: CommitHash,
    pub outcome: PickOutcome,
    /// Git's own lines worth showing: `Auto-merging`, every `CONFLICT`, the
    /// hints about continuing and skipping, `nothing to commit`. Stdout first,
    /// then stderr; at most [`MAX_SAID_LINES`] lines and [`MAX_SAID_BYTES`]
    /// bytes.
    pub said: Vec<String>,
}

/// Why a cherry-pick or a revert did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PickError {
    /// The request was refused before Git ran, or names something this client
    /// will not hand over: the sentence is shown as it is.
    Options(String),
    /// A commit id resolves to no commit, or to something that is not one: Git's
    /// words for it, and never a prediction in their place.
    Unknown(String),
    /// Git ran and refused, and changed nothing: `HEAD` and the index are as
    /// they were. What Git said, and the command that said it.
    Refused {
        command: &'static str,
        stderr: String,
    },
    /// Git already has an operation in progress, or unmerged paths with no
    /// operation at all, so the sequence was not started; the sentence says what
    /// Git has in progress.
    Busy(String),
    /// Anything else Git failed at.
    Git(GitFailure),
}

impl fmt::Display for PickError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Options(reason) => write!(formatter, "{reason}"),
            Self::Unknown(reason) => write!(formatter, "{reason}"),
            Self::Refused { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Busy(reason) => write!(formatter, "{reason}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for PickError {}

impl From<GitFailure> for PickError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Asks Git what cherry-picking `request`'s commits onto the current branch of
/// the worktree at `root` would do, without changing anything.
///
/// Every commit id is checked to be a full id naming a commit, and the
/// `mainline` rule is judged, before the first prediction is made, so a request
/// that could not run does not preview either. Each commit is then tried on its
/// own against `HEAD` — a prediction, not the sequence.
pub fn preview_pick(root: &Path, request: &PickRequest) -> Result<PickPreview, PickError> {
    let plan = prepare(root, &request.commits, request.mainline, "cherry-pick")?;
    preview(root, &plan, request.mainline, Direction::Pick)
}

/// Asks Git what reverting `request`'s commits on the current branch of the
/// worktree at `root` would do, without changing anything: the same reading as
/// [`preview_pick`], with each commit undone rather than applied.
pub fn preview_revert(root: &Path, request: &RevertRequest) -> Result<PickPreview, PickError> {
    let plan = prepare(root, &request.commits, request.mainline, "revert")?;
    preview(root, &plan, request.mainline, Direction::Revert)
}

/// Cherry-picks `request`'s commits onto the current branch of the worktree at
/// `root`.
///
/// The commits reach Git as full commit ids behind a `--`, in the order given.
/// What the pick did is read from `HEAD` before and after, from what
/// [`super::ongoing::probe`] reports and from the unmerged paths of the index,
/// never from an exit status: a sequence that stopped is
/// [`PickOutcome::Stopped`] and the operation strip takes over from there, and
/// one Git refused — local changes in the way, a merge without a `mainline` —
/// is [`PickError::Refused`] with Git's words, `HEAD` and the index untouched.
pub fn cherry_pick(root: &Path, request: &PickRequest) -> Result<PickReport, PickError> {
    let plan = prepare(root, &request.commits, request.mainline, "cherry-pick")?;
    refuse_busy(root)?;
    let options = if request.record_origin {
        &["-x"][..]
    } else {
        &[][..]
    };
    let args = sequence_args("cherry-pick", options, request.mainline, &plan.entries);
    run_sequence(root, &plan.head, args, PICK_COMMAND, "cherry-pick")
}

/// Reverts `request`'s commits on the current branch of the worktree at `root`,
/// with `--no-edit` so the message Git prepared is committed as it stands. Read
/// exactly as [`cherry_pick`] reads a pick.
pub fn revert(root: &Path, request: &RevertRequest) -> Result<PickReport, PickError> {
    let plan = prepare(root, &request.commits, request.mainline, "revert")?;
    refuse_busy(root)?;
    let args = sequence_args("revert", &["--no-edit"], request.mainline, &plan.entries);
    run_sequence(root, &plan.head, args, REVERT_COMMAND, "revert")
}

/// Which way a step goes: the change of the commit comes in, or goes out.
#[derive(Clone, Copy)]
enum Direction {
    Pick,
    Revert,
}

impl Direction {
    /// The sentence that says why a root commit cannot be tried this way.
    fn untried(self, short: &str) -> String {
        match self {
            Self::Pick => {
                format!("{short} has no parent, so there is no base to try it against")
            }
            Self::Revert => {
                format!("{short} has no parent, so there is nothing to try the revert against")
            }
        }
    }
}

/// What validation read about a request: the commits as Git describes them,
/// where `HEAD` is, and the branch that names it.
struct Plan {
    entries: Vec<Entry>,
    head: CommitHash,
    branch: Option<String>,
}

/// One requested commit, described for the preview and the report.
struct Entry {
    oid: CommitHash,
    short: String,
    subject: String,
    /// Empty for a root commit, in Git's parent order.
    parents: Vec<CommitHash>,
}

/// One commit as [`describe`] reads it.
struct Described {
    short: String,
    subject: String,
    parents: Vec<CommitHash>,
}

/// Reads a request and refuses what must not reach Git: no commit at all, an id
/// that is not a full one, one that names no commit, an unborn `HEAD`, and a
/// `mainline` that names no parent of a merge or is given where no commit is a
/// merge. Everything is settled before anything is predicted or run.
fn prepare(
    root: &Path,
    commits: &[CommitHash],
    mainline: Option<usize>,
    verb: &str,
) -> Result<Plan, PickError> {
    if commits.is_empty() {
        return Err(PickError::Options(format!(
            "No commit was selected to {verb}; no Git command was run"
        )));
    }
    for oid in commits {
        if !is_full_oid(&oid.0) {
            return Err(PickError::Options(format!(
                "{} is not a full commit id, so this client will not hand it to Git; no Git \
                 command was run",
                oid.0
            )));
        }
        // The `^{commit}` suffix keeps a blob or tree object id from being read
        // as file contents instead of a commit.
        let named = format!("{}^{{commit}}", oid.0);
        let output = run_git(
            root,
            [
                "rev-parse",
                "--verify",
                // Everything past it is a revision, never an option.
                "--end-of-options",
                named.as_str(),
            ],
            &[0, 1, 128],
            &[],
        )?;
        if !is_full_oid(&line(&output.stdout)) {
            let words = words(&output.stdout, &output.stderr);
            return Err(PickError::Unknown(if words.is_empty() {
                format!("Git has no commit {} in this repository", oid.0)
            } else {
                format!("Git has no commit {} in this repository: {words}", oid.0)
            }));
        }
    }
    let head = head(root)?.ok_or_else(|| {
        PickError::Options(format!(
            "Nothing to {verb} onto: this repository has no commits yet; no Git command was run"
        ))
    })?;
    let described = describe(root, commits)?;
    let mut entries = Vec::new();
    for oid in commits {
        let found = described.get(&oid.0).ok_or_else(|| {
            PickError::Unknown(format!(
                "Git did not describe {}, though it names a commit",
                oid.0
            ))
        })?;
        entries.push(Entry {
            oid: oid.clone(),
            short: found.short.clone(),
            subject: found.subject.clone(),
            parents: found.parents.clone(),
        });
    }
    check_mainline(&entries, mainline)?;
    let branch = optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    Ok(Plan {
        entries,
        head,
        branch,
    })
}

/// Judges the `mainline` the request names against the commits it names: a
/// merge commit needs one, and it has to be a parent every merge of the request
/// has.
fn check_mainline(entries: &[Entry], mainline: Option<usize>) -> Result<(), PickError> {
    let merges: Vec<&Entry> = entries
        .iter()
        .filter(|entry| entry.parents.len() > 1)
        .collect();
    let Some(number) = mainline else {
        return merges.first().map_or(Ok(()), |merge| {
            Err(PickError::Options(format!(
                "{} {} is a merge commit, so the request must name the parent its changes are \
                 taken relative to (1..={}), as Git refuses a merge without --mainline; no Git \
                 command was run",
                merge.short,
                merge.subject,
                merge.parents.len()
            )))
        });
    };
    if merges.is_empty() {
        return Err(PickError::Options(
            "A mainline parent was named, but no commit of this request is a merge, so there is \
             no parent to choose; no Git command was run"
                .to_string(),
        ));
    }
    for merge in &merges {
        if number == 0 || number > merge.parents.len() {
            return Err(PickError::Options(format!(
                "{} {} is a merge with {} parents, so parent {number} is not one of them; no Git \
                 command was run",
                merge.short,
                merge.subject,
                merge.parents.len()
            )));
        }
    }
    Ok(())
}

/// Abbreviation, subject and parents of each of `commits`, as Git describes
/// them, keyed by full id.
fn describe(root: &Path, commits: &[CommitHash]) -> Result<HashMap<String, Described>, PickError> {
    let mut args: Vec<OsString> = vec![
        "log".into(),
        "--no-walk=unsorted".into(),
        // A signature or a note would be printed above or below the subject.
        "--no-show-signature".into(),
        "--no-notes".into(),
        DESCRIBE_FORMAT.into(),
    ];
    args.extend(commits.iter().map(|oid| OsString::from(oid.0.clone())));
    let output = run_git(root, args, &[0], &[])?;
    Ok(described_from(&output.stdout))
}

/// Reads what `git log --no-walk=unsorted` printed: four NUL-separated fields
/// per commit, and a record with fewer is skipped rather than shifted.
fn described_from(stdout: &[u8]) -> HashMap<String, Described> {
    let mut described = HashMap::new();
    for record in stdout
        .split(|byte| *byte == b'\n')
        .filter(|record| !record.is_empty())
    {
        let fields: Vec<&[u8]> = record.splitn(4, |byte| *byte == 0).collect();
        if let Some([oid, parents, short, subject]) = fields.first_chunk::<4>() {
            described.insert(
                lossy(oid),
                Described {
                    short: lossy(short),
                    subject: lossy(subject),
                    parents: parents
                        .split(|byte| *byte == b' ')
                        .filter(|parent| !parent.is_empty())
                        .map(|parent| CommitHash(lossy(parent)))
                        .collect(),
                },
            );
        }
    }
    described
}

/// The preview of a prepared request: each commit tried on its own against
/// `HEAD`, with the tree of `HEAD` deciding which steps would change nothing.
fn preview(
    root: &Path,
    plan: &Plan,
    mainline: Option<usize>,
    direction: Direction,
) -> Result<PickPreview, PickError> {
    let head_tree = tree_of(root, &plan.head)?;
    let mut steps = Vec::new();
    for entry in &plan.entries {
        // The parent the change is taken relative to: the one the request named
        // for a merge, the only one otherwise.
        let parent = mainline
            .and_then(|number| number.checked_sub(1))
            .and_then(|at| entry.parents.get(at))
            .or_else(|| entry.parents.first());
        let mut step = Step {
            oid: entry.oid.clone(),
            short: entry.short.clone(),
            subject: entry.subject.clone(),
            conflicts: Vec::new(),
            unknown: None,
            already_there: false,
        };
        match parent {
            None => step.unknown = Some(direction.untried(&entry.short)),
            // A revert swaps the two: the change is undone over the commit
            // itself, which is what applying its reverse means.
            Some(parent) => {
                let (base, theirs) = match direction {
                    Direction::Pick => (parent, &entry.oid),
                    Direction::Revert => (&entry.oid, parent),
                };
                let (conflicts, unknown, already_there) =
                    merge_tree(root, base, theirs, &plan.head, &head_tree)?;
                step.conflicts = conflicts;
                step.unknown = unknown;
                step.already_there = already_there;
            }
        }
        steps.push(step);
    }
    Ok(PickPreview {
        steps,
        branch: plan.branch.clone(),
    })
}

/// Merges `theirs` into `head` in a temporary index over `base` and reports the
/// paths that stay conflicted, why not even a prediction could be made, and
/// whether the result is `head`'s own tree — a step that would change nothing.
///
/// For a pick `base` is the commit's parent and `theirs` the commit; for a
/// revert they swap, which is what undoing a change is. Exit status 0 is a clean
/// merge and 1 conflicts, as Git documents `merge-tree`; anything else leaves
/// the list empty and the reason in the second element, with Git's words.
fn merge_tree(
    root: &Path,
    base: &CommitHash,
    theirs: &CommitHash,
    head: &CommitHash,
    head_tree: &CommitHash,
) -> Result<(Vec<GitPath>, Option<String>, bool), PickError> {
    let args: Vec<OsString> = vec![
        "merge-tree".into(),
        "--write-tree".into(),
        "--name-only".into(),
        format!("--merge-base={}", base.0).into(),
        head.0.clone().into(),
        theirs.0.clone().into(),
    ];
    let output = run_git_any(root, args, &[])?;
    if !matches!(output.status.code(), Some(0) | Some(1)) {
        let text = words(&output.stdout, &output.stderr);
        return Ok((
            Vec::new(),
            Some(if text.is_empty() {
                "git merge-tree did not answer".to_string()
            } else {
                text
            }),
            false,
        ));
    }
    let tree = first_line(&output.stdout);
    if !is_full_oid(&tree) {
        return Err(GitFailure::new(
            MERGE_TREE_COMMAND,
            format!("Git merge-tree started with {tree:?} instead of a tree id"),
        )
        .into());
    }
    Ok((conflicted_paths(&output.stdout)?, None, tree == head_tree.0))
}

/// The conflicted paths of `git merge-tree --name-only` output: a tree id, then
/// one path per line until an empty line, then Git's messages about them.
fn conflicted_paths(stdout: &[u8]) -> Result<Vec<GitPath>, PickError> {
    let mut lines = stdout
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    let Some(tree) = lines.next() else {
        return Err(GitFailure::new(MERGE_TREE_COMMAND, "Git merge-tree printed nothing").into());
    };
    if !is_full_oid(&lossy(tree)) {
        return Err(GitFailure::new(
            MERGE_TREE_COMMAND,
            format!(
                "Git merge-tree started with {:?} instead of a tree id",
                lossy(tree)
            ),
        )
        .into());
    }
    Ok(lines
        .take_while(|line| !line.is_empty())
        .map(|line| GitPath::from_bytes(line.to_vec()))
        .collect())
}

/// The first line of `stdout`, without its line end.
fn first_line(stdout: &[u8]) -> String {
    lossy(
        stdout
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default(),
    )
}

/// The tree of `oid`, which is how a step that would change nothing is told:
/// merge-tree answering with `HEAD`'s own tree means the change is already
/// there, or already out.
fn tree_of(root: &Path, oid: &CommitHash) -> Result<CommitHash, PickError> {
    let named = format!("{}^{{tree}}", oid.0);
    let output = run_git(
        root,
        ["rev-parse", "--verify", "--end-of-options", named.as_str()],
        &[0],
        &[],
    )?;
    Ok(full_oid(TREE_COMMAND, &line(&output.stdout))?)
}

/// The arguments of the sequence itself. The commits are full object ids behind
/// a `--`, and `--mainline` is passed only when the request names one, which
/// validation has already matched against the merges of the request.
fn sequence_args(
    command: &str,
    options: &[&str],
    mainline: Option<usize>,
    entries: &[Entry],
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![command.into()];
    args.extend(options.iter().map(OsString::from));
    if let Some(number) = mainline {
        args.push("--mainline".into());
        args.push(number.to_string().into());
    }
    args.push("--".into());
    args.extend(
        entries
            .iter()
            .map(|entry| OsString::from(entry.oid.0.clone())),
    );
    args
}

/// Refuses to start a sequence on top of what Git already has: an operation in
/// progress, state files this client does not recognise, or unmerged paths with
/// no operation at all — Git would refuse every one of them itself.
fn refuse_busy(root: &Path) -> Result<(), PickError> {
    match ongoing::probe(root)? {
        Progress::Running(ongoing) => Err(PickError::Busy(format!(
            "Git has a {} in progress, so nothing new can be started; continue or abort it first",
            ongoing.operation.noun()
        ))),
        Progress::Unrecognized { detail } => Err(PickError::Busy(format!(
            "Git's in-progress state is not recognised ({detail}), so nothing new can be started"
        ))),
        Progress::None => {
            let count = ongoing::conflicts(root)?.len();
            if count == 0 {
                return Ok(());
            }
            Err(PickError::Busy(format!(
                "{count} {} still unmerged with no operation in progress, so Git would refuse to \
                 start; mark {} resolved first",
                if count == 1 { "path is" } else { "paths are" },
                if count == 1 { "it" } else { "them" }
            )))
        }
    }
}

/// Runs the sequence and reads what it did from the repository and from Git's
/// words.
fn run_sequence(
    root: &Path,
    from: &CommitHash,
    args: Vec<OsString>,
    command: &'static str,
    verb: &'static str,
) -> Result<PickReport, PickError> {
    // Any exit status means Git ran to the end; the repository says what it did.
    let output = run_git_any(root, args, &[])?;
    let said = said(&output.stdout, &output.stderr);
    let after = head(root)?
        .ok_or_else(|| GitFailure::new(command, "HEAD named no commit after the sequence ran"))?;
    let conflicts = ongoing::conflicts(root)?;
    let paths = || {
        conflicts
            .iter()
            .map(|conflict| conflict.path.clone())
            .collect::<Vec<_>>()
    };
    let outcome = match ongoing::probe(root)? {
        Progress::Running(ongoing) => match ongoing.operation {
            Operation::CherryPick { commit, remaining }
            | Operation::Revert { commit, remaining } => PickOutcome::Stopped {
                at: commit.oid,
                done: count(root, from, &after)?,
                remaining,
                conflicts: paths(),
            },
            other => {
                return Err(GitFailure::new(
                    command,
                    format!(
                        "Git left a {} in progress after the sequence ran",
                        other.noun()
                    ),
                )
                .into());
            }
        },
        Progress::Unrecognized { detail } => {
            return Err(put_back(root, command, verb, from, &output, &detail));
        }
        Progress::None if after != *from => PickOutcome::Applied {
            from: from.clone(),
            to: after.clone(),
            applied: count(root, from, &after)?,
        },
        Progress::None if !conflicts.is_empty() => {
            return Err(GitFailure::new(
                command,
                format!(
                    "Git left {} unmerged and nothing in progress to continue: {}",
                    conflicts.len(),
                    words(&output.stdout, &output.stderr)
                ),
            )
            .into());
        }
        Progress::None => {
            return Err(PickError::Refused {
                command,
                stderr: refusal_words(&output),
            });
        }
    };
    Ok(PickReport {
        from: from.clone(),
        outcome,
        said,
    })
}

/// What Git said about a sequence that did nothing — or that it said nothing.
fn refusal_words(output: &Output) -> String {
    let text = words(&output.stdout, &output.stderr);
    if text.is_empty() {
        "Git said nothing about why it did nothing".to_string()
    } else {
        text
    }
}

/// Puts the repository back after Git refused the sequence and left its
/// sequencer behind, which is what it does when a commit past the first cannot
/// be applied: `git status` then says the sequence is in progress while no file
/// names the commit it stopped on, so the operation strip has nothing to
/// continue or abort. Nothing else can undo it, so the sequence is aborted here
/// and what Git said about what stood in the way is the refusal, with `HEAD`
/// and the index where they were — the first commits applied before the refusal
/// included, since they were this sequence's. When the abort does not put it
/// back, the failure says what Git left and what the abort answered.
fn put_back(
    root: &Path,
    command: &'static str,
    verb: &'static str,
    from: &CommitHash,
    output: &Output,
    detail: &str,
) -> PickError {
    let mut failure = GitFailure::new(command, refusal_words(output));
    failure.abort_attempted = true;
    let back = run_git_any(root, [verb, "--abort"], &[]);
    let answered = match &back {
        Ok(back) => words(&back.stdout, &back.stderr),
        Err(error) => error.to_string(),
    };
    let restored = matches!(head(root), Ok(Some(after)) if after == *from)
        && matches!(ongoing::probe(root), Ok(Progress::None));
    if restored {
        return PickError::Refused {
            command,
            stderr: failure.stderr,
        };
    }
    failure.abort_result = Some(answered.clone());
    failure.stderr = format!(
        "{}; Git left {detail} and aborting the sequence did not put it back: {answered}",
        failure.stderr
    );
    PickError::Git(failure)
}

/// How many commits `from..to` names: what a sequence applied before it
/// finished or stopped.
fn count(root: &Path, from: &CommitHash, to: &CommitHash) -> Result<usize, PickError> {
    let range = format!("{}..{}", from.0, to.0);
    let output = run_git(root, ["rev-list", "--count", range.as_str()], &[0], &[])?;
    line(&output.stdout)
        .trim()
        .parse::<usize>()
        .map_err(|_| GitFailure::new(COUNT_COMMAND, "unexpected output").into())
}

/// The commit `HEAD` names, `None` while the current branch is unborn.
fn head(root: &Path) -> Result<Option<CommitHash>, PickError> {
    Ok(
        optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?
            .map(|oid| full_oid(VERIFY_COMMAND, &oid))
            .transpose()?,
    )
}

/// What Git printed that is worth showing, stdout first and then stderr, with
/// the carriage returns of its progress lines read as line ends: at most
/// [`MAX_SAID_LINES`] lines and [`MAX_SAID_BYTES`] bytes, and a count of what
/// was dropped.
fn said(stdout: &[u8], stderr: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut dropped = 0usize;
    let mut bytes = 0usize;
    for stream in [stdout, stderr] {
        for line in String::from_utf8_lossy(stream)
            .split(['\n', '\r'])
            .map(str::trim_end)
            .filter(|line| !line.is_empty())
        {
            if lines.len() >= MAX_SAID_LINES || bytes + line.len() > MAX_SAID_BYTES {
                dropped += 1;
                continue;
            }
            bytes += line.len() + 1;
            lines.push(line.to_string());
        }
    }
    if dropped == 1 {
        lines.push("… and 1 more line".to_string());
    } else if dropped > 1 {
        lines.push(format!("… and {dropped} more lines"));
    }
    lines
}

/// What Git printed on both streams, trimmed: stderr when it said anything, as
/// a refusal does, and stdout otherwise.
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

    fn oid(digit: char) -> CommitHash {
        CommitHash(digit.to_string().repeat(40))
    }

    fn entry(digit: char, parents: usize) -> Entry {
        Entry {
            oid: oid(digit),
            short: format!("{digit}1b2c3d"),
            subject: "a subject".to_string(),
            parents: (0..parents)
                .map(|n| CommitHash(format!("{n:040}")))
                .collect(),
        }
    }

    #[test]
    fn a_description_is_looked_up_by_full_id() {
        let stdout = format!(
            "{}\0{}\0a1b2c3d\0Add f.txt\n{}\0\0e4f5a6b\0Subject\twith a tab",
            "a".repeat(40),
            "c".repeat(40),
            "b".repeat(40)
        );
        let described = described_from(stdout.as_bytes());
        let found = described.get(&"a".repeat(40)).expect("described");
        assert_eq!(found.short, "a1b2c3d");
        assert_eq!(found.parents, [oid('c')]);
        let root = described.get(&"b".repeat(40)).expect("described");
        assert!(root.parents.is_empty(), "a root commit lists no parent");
        assert_eq!(root.subject, "Subject\twith a tab");
        // A record with fewer than four fields is skipped, not shifted.
        assert!(described_from(format!("{}\0a1b2c3d\n", "c".repeat(40)).as_bytes()).is_empty());
        assert!(described_from(b"").is_empty());
    }

    #[test]
    fn merge_tree_output_splits_into_a_tree_and_the_conflicted_paths() {
        let stdout = format!(
            "{}\nf.txt\ng.txt\n\nAuto-merging f.txt\nCONFLICT (content): Merge conflict in f.txt\n",
            "a".repeat(40)
        );
        assert_eq!(
            conflicted_paths(stdout.as_bytes()).unwrap(),
            [GitPath::from("f.txt"), GitPath::from("g.txt")]
        );
        // A clean merge prints the tree and nothing else; a SHA-256 repository
        // prints a longer one.
        let clean = format!("{}\n", "b".repeat(40));
        assert_eq!(first_line(clean.as_bytes()), "b".repeat(40));
        assert!(conflicted_paths(clean.as_bytes()).unwrap().is_empty());
        assert!(
            conflicted_paths(format!("{}\n", "c".repeat(64)).as_bytes())
                .unwrap()
                .is_empty()
        );
        assert!(conflicted_paths(b"").is_err());
        assert!(conflicted_paths(b"not a tree\nf.txt\n").is_err());
        assert_eq!(first_line(b"tree\nrest"), "tree");
        assert_eq!(first_line(b""), "");
    }

    #[test]
    fn the_mainline_rule_is_judged_before_git_runs() {
        let plain = [entry('a', 1)];
        assert_eq!(check_mainline(&plain, None), Ok(()));
        assert!(matches!(
            check_mainline(&plain, Some(1)),
            Err(PickError::Options(reason)) if reason.contains("no commit of this request is a merge")
        ));
        let merges = [entry('a', 1), entry('b', 2)];
        assert!(matches!(
            check_mainline(&merges, None),
            Err(PickError::Options(reason)) if reason.starts_with("b1b2c3d a subject is a merge commit")
        ));
        assert_eq!(check_mainline(&merges, Some(1)), Ok(()));
        assert_eq!(check_mainline(&merges, Some(2)), Ok(()));
        for number in [0, 3] {
            assert!(
                matches!(
                    check_mainline(&merges, Some(number)),
                    Err(PickError::Options(reason)) if reason.contains(&format!("parent {number} is not one of them"))
                ),
                "{number}"
            );
        }
    }

    #[test]
    fn arguments_name_the_options_and_never_a_name_that_was_typed() {
        let entries = [entry('a', 1), entry('b', 1)];
        let shown = |args: Vec<OsString>| {
            args.into_iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        assert_eq!(
            shown(sequence_args("cherry-pick", &[], None, &entries)),
            ["cherry-pick", "--", a.as_str(), b.as_str()]
        );
        assert_eq!(
            shown(sequence_args("cherry-pick", &["-x"], Some(2), &entries)),
            [
                "cherry-pick",
                "-x",
                "--mainline",
                "2",
                "--",
                a.as_str(),
                b.as_str()
            ]
        );
        assert_eq!(
            shown(sequence_args("revert", &["--no-edit"], None, &entries))[1],
            "--no-edit"
        );
    }

    #[test]
    fn a_root_commit_is_not_tried_and_says_why() {
        assert_eq!(
            Direction::Pick.untried("1a2b3c4"),
            "1a2b3c4 has no parent, so there is no base to try it against"
        );
        assert_eq!(
            Direction::Revert.untried("1a2b3c4"),
            "1a2b3c4 has no parent, so there is nothing to try the revert against"
        );
    }

    #[test]
    fn lines_are_capped_by_count_and_by_size() {
        assert_eq!(
            said(b"Auto-merging f.txt\n", b"error: could not apply\n"),
            ["Auto-merging f.txt", "error: could not apply"]
        );
        let many: String = (0..300).map(|n| format!("line {n}\n")).collect();
        let capped = said(many.as_bytes(), b"");
        assert_eq!(capped.len(), MAX_SAID_LINES + 1);
        assert_eq!(capped.last().unwrap(), "… and 100 more lines");
        let long = format!("{}\n", "x".repeat(MAX_SAID_BYTES + 1));
        assert_eq!(said(long.as_bytes(), b""), ["… and 1 more line"]);
        assert!(said(b"", b"").is_empty());
    }

    #[test]
    fn words_prefer_what_git_said_on_stderr() {
        assert_eq!(words(b"", b"fatal: nope\n"), "fatal: nope");
        assert_eq!(
            words(
                b"On branch main\nnothing to commit, working tree clean\n",
                b""
            ),
            "On branch main\nnothing to commit, working tree clean"
        );
        assert_eq!(words(b"", b""), "");
    }

    #[test]
    fn errors_are_one_sentence_each() {
        assert_eq!(
            PickError::Options("nothing selected".into()).to_string(),
            "nothing selected"
        );
        assert_eq!(
            PickError::Unknown("Git has no commit x".into()).to_string(),
            "Git has no commit x"
        );
        assert_eq!(
            PickError::Refused {
                command: PICK_COMMAND,
                stderr: "fatal: cherry-pick failed".into(),
            }
            .to_string(),
            format!("{PICK_COMMAND}: fatal: cherry-pick failed")
        );
        assert_eq!(
            PickError::Busy("Git has a merge in progress".into()).to_string(),
            "Git has a merge in progress"
        );
        let failure: PickError = GitFailure::new(COUNT_COMMAND, "x").into();
        assert_eq!(failure.to_string(), format!("{COUNT_COMMAND}: x"));
        assert!(std::error::Error::source(&failure).is_none());
    }
}
