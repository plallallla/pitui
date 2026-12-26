//! Merging and rebasing — previewed, then run — and the conflicts an operation
//! stops on: the Git side of the conflict assistant.
//!
//! [`preview_merge`] and [`preview_rebase`] change nothing. A merge is read off
//! the relation of `HEAD` to the source and off `git merge-tree --write-tree
//! --name-only`, which merges two commits into a temporary index and prints the
//! tree it made, the paths that stayed conflicted and its own messages about
//! them. Its exit status is read as Git documents it — 0 for a clean merge, 1
//! for conflicts — and anything else, including the unrelated histories it
//! refuses, leaves `unknown` saying so: a prediction is never invented.
//!
//! A rebase has no dry run at all. [`preview_rebase`] tries each commit of
//! `<onto>..<branch>` against `onto` on its own, with `--merge-base=<parent>`
//! standing in for the history a real rebase would have replayed by then, so
//! the answer is a prediction in the plain sense: a commit that conflicts here
//! may apply cleanly once the commits before it are replayed, and the other way
//! round. Whether a rebase would touch anything at all is read from the merge
//! base, exactly as Git decides it: a branch that already has `onto` in its
//! history is up to date, and one that only lacks commits of `onto` is
//! fast-forwarded.
//!
//! [`merge`] and [`rebase`] take no exit status for an answer, because Git
//! builds disagree on it: a merge that stops on conflicts exits 1, one that
//! local changes block exits 2, an impossible `--ff-only` exits 128, and Git
//! 2.54 folds every result to 0 or 1 where 2.56 keeps 1 for conflicts. Both
//! read the repository instead — `HEAD` before and after, the unmerged paths of
//! the index, what [`super::ongoing::probe`] reports — and Git's words for the
//! parts the repository does not record: `Already up to date`, `Squash commit --
//! not updating HEAD`, `Created autostash`, `Applied autostash`. A failure after
//! which `HEAD` and the index are as they were is a [`MergeError::Refused`] with
//! what Git said; only a failure that changed something is a
//! [`MergeError::Git`]. What became of an autostash is classified exactly as
//! [`super::sync_ops`] classifies a pull's, and settled from the index once Git
//! is done.
//!
//! A conflict is settled three ways here. [`side_effects`] says what taking one
//! side whole would do — which files that side's version would overwrite, which
//! files it would remove, because that side deleted them — and [`take_side`]
//! does it: `git checkout --ours|--theirs` writes the side into the working
//! tree and leaves the index stages alone, so the paths are staged afterwards,
//! and a path whose side has no version is removed with `git rm --quiet
//! --force`, which deletes the file and resolves the path. The force and the
//! deletion are there because the person was shown the deletion first. For one
//! file at a time, [`read_conflict_file`] and [`read_version`] hand the editor
//! the working-tree file and the three stage blobs, [`save_resolution`] writes
//! the editor's bytes back and stages them — only when the file still holds
//! what the editor loaded — and [`run_mergetool`] runs the external tool the
//! configuration names and then reads the file again, because `git mergetool`
//! stages a path whose tool exited 0 under `trustExitCode` whether or not
//! conflict markers are left in it: the tool's exit status is no proof of
//! anything, and `markers_left` and `staged_by_git` are two readings, not one
//! conclusion.

use std::{
    collections::HashMap,
    ffi::OsString,
    fmt, fs,
    io::{self, Read},
    path::Path,
    process::Output,
};

use pitui_core::{CommitHash, GitPath};

use crate::GitFailure;

use super::{
    blob::{BlobRead, MAX_BLOB_BYTES, object_blob, worktree_blob},
    full_oid, is_full_oid, line, lossy,
    ongoing::{self, Conflict, Operation, Progress, Version},
    optional,
    patch::refuse_outside_worktree,
    ref_ops::{branch_exists, check_name},
    run_git, run_git_any,
    sync_ops::{self, Autostash},
    writes::{self, WriteRequest, check_paths, pathspec_args, pathspec_input},
};

/// The commands whose names a failure of this module reports, without an
/// object id or a path in them: those belong in what Git said.
const MERGE_COMMAND: &str = "git merge --no-edit [--ff|--no-ff|--ff-only] [--squash|--no-commit] \
     [-m <message>] [--allow-unrelated-histories] [--autostash|--no-autostash] -- <commit>";
const REBASE_COMMAND: &str =
    "git rebase [--autostash|--no-autostash] [--update-refs] -- <commit> [<branch>]";
const MERGE_TREE_COMMAND: &str =
    "git merge-tree --write-tree --name-only [--merge-base=<commit>] <commit> <commit>";
const RESOLVE_COMMAND: &str =
    "git --literal-pathspecs checkout [--ours|--theirs] --pathspec-from-file=- --pathspec-file-nul";
const REMOVE_COMMAND: &str =
    "git --literal-pathspecs rm --quiet --force --pathspec-from-file=- --pathspec-file-nul";
const REF_COMMAND: &str = "git rev-parse --verify --quiet <ref>";
const MERGE_BASE_COMMAND: &str = "git merge-base <commit> <commit>";
const COUNT_COMMAND: &str = "git rev-list --left-right --count <head>...<source>";
const RANGE_COMMAND: &str = "git rev-list --reverse --no-merges <onto>..<branch>";
const SAVE_COMMAND: &str = "write <path>";
const READ_COMMAND: &str = "read <path>";

/// `--format` of the `git log --no-walk=unsorted` that describes commits: three
/// NUL-separated fields per commit.
const DESCRIBE_FORMAT: &str = "--format=%H%x00%h%x00%s";

/// Lines of what Git said that a report keeps, and bytes of them: enough for
/// every `Auto-merging` and `CONFLICT` line of a real merge, short enough for a
/// notice.
const MAX_SAID_LINES: usize = 200;
const MAX_SAID_BYTES: usize = 16 * 1024;

/// What `git mergetool` says when no tool is configured, in this client's own
/// words: Git's own message goes on to try a tool anyway.
const NO_MERGETOOL: &str = "No merge tool is configured, so no external editor was started. Set \
     one — for example `git config merge.tool vimdiff`, or merge.guitool for a graphical one — or \
     resolve the file in the merge editor here";

/// What this module says when the current branch has no commit yet.
const UNBORN: &str = "The current branch has no commit yet, so there is nothing to merge into; no Git command \
     was run";
const NO_HEAD: &str =
    "HEAD names no commit yet, so there is nothing to rebase; no Git command was run";
const EMPTY_BRANCH: &str = "The branch to rebase is named by its short name, and this name is empty; no Git command \
     was run";

/// How a merge treats `HEAD`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MergeMode {
    /// A merge commit when the branches diverged, a fast-forward when they did
    /// not: Git's default.
    #[default]
    MergeCommit,
    /// A merge commit even where a fast-forward would do.
    NoFastForward,
    /// Only when `HEAD` is an ancestor of the source; diverged is refused.
    FastForwardOnly,
    /// The source's changes land in the index and the working tree, `HEAD` stays
    /// where it is, and the person commits them as one commit.
    Squash,
    /// Everything but the commit: the merge waits in the index for a continue.
    NoCommit,
}

impl MergeMode {
    /// Whether Git would move `HEAD` itself where the branches did not diverge:
    /// every mode but [`MergeMode::NoFastForward`], which makes a merge commit
    /// instead, and [`MergeMode::Squash`], which never moves `HEAD`.
    fn fast_forwards(self) -> bool {
        matches!(
            self,
            Self::MergeCommit | Self::FastForwardOnly | Self::NoCommit
        )
    }
}

/// What a merge is asked to do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MergeRequest {
    /// What comes in: a branch, a tag, a commit id, `HEAD~2`. Resolved to a full
    /// commit id before anything runs.
    pub source: String,
    pub mode: MergeMode,
    /// The message of the merge commit; `None`, empty or whitespace leaves Git's
    /// own, which names the commit merged in. It reaches Git as the one
    /// argument after `-m`, which is the only way `git merge` takes a message.
    pub message: Option<String>,
    /// Two histories with no common ancestor may be merged.
    pub allow_unrelated: bool,
    /// Local changes are stashed before the merge and put back after it, by Git's
    /// own `--autostash`.
    pub autostash: bool,
}

/// What a merge would do, as far as Git can say beforehand.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Preview {
    /// `HEAD` is an ancestor of the source and the mode lets Git move it: it
    /// would fast-forward to `to`.
    FastForward { to: CommitHash },
    /// The two trees would be merged; `conflicts` is what `merge-tree` predicts,
    /// empty for a clean merge. A squash lands here too, since the content is
    /// the same and only the commit is skipped.
    Merge { conflicts: Vec<GitPath> },
    /// The two histories share no ancestor; only [`MergeRequest::allow_unrelated`]
    /// merges them.
    Unrelated,
    /// The source is already contained in `HEAD`.
    UpToDate,
}

/// What a merge would do and how far the two sides are apart.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergePreview {
    /// The source as it was asked for, not as it was resolved.
    pub source: String,
    pub preview: Preview,
    /// Commits `HEAD` has that the source lacks.
    pub ahead: usize,
    /// Commits the source has that `HEAD` lacks.
    pub behind: usize,
    /// Why the conflicts of a [`Preview::Merge`] could not be predicted, with
    /// Git's words; `None` when they were, clean or not.
    pub unknown: Option<String>,
}

/// Asks Git what merging `request`'s source into the current branch would do,
/// without changing anything.
///
/// The source is resolved to a full commit id first, so a name that is no commit
/// is [`MergeError::Unknown`] with Git's words rather than a preview of
/// something else. Conflicts come from `git merge-tree`, which needs a commit on
/// both sides; an answer Git did not give in the shape it documents leaves
/// [`MergePreview::unknown`] saying so and the conflict list empty.
pub fn preview_merge(root: &Path, request: &MergeRequest) -> Result<MergePreview, MergeError> {
    let source = resolve(root, &request.source, "merge source")?;
    let head = head(root)?.ok_or_else(|| MergeError::Options(UNBORN.to_string()))?;
    let (ahead, behind) = relation(root, &head, &source)?;
    let base = merge_base(root, &head, &source)?;
    let (preview, unknown) = if base.as_ref() == Some(&source) {
        (Preview::UpToDate, None)
    } else if base.is_none() && !request.allow_unrelated {
        (Preview::Unrelated, None)
    } else if base.as_ref() == Some(&head) && request.mode.fast_forwards() {
        (Preview::FastForward { to: source }, None)
    } else {
        let (conflicts, unknown) = merge_tree(root, None, base.is_none(), &head, &source)?;
        (Preview::Merge { conflicts }, unknown)
    };
    Ok(MergePreview {
        source: request.source.clone(),
        preview,
        ahead,
        behind,
        unknown,
    })
}

/// What a merge did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MergeOutcome {
    /// `HEAD` was an ancestor of the source and moved to it: `from` and `to`
    /// are the two commits.
    FastForwarded { from: CommitHash, to: CommitHash },
    /// A merge commit `oid` was made, with the source as its second parent.
    Merged { oid: CommitHash },
    /// [`MergeMode::NoCommit`]: the merge is in the index and the working tree,
    /// `MERGE_HEAD` waits for a continue.
    NotCommitted,
    /// Git stopped on these unmerged paths; the operation strip takes over.
    Stopped { conflicts: Vec<GitPath> },
    /// [`MergeMode::Squash`]: the changes are staged and `HEAD` did not move.
    /// There is nothing to continue — the person commits — even when
    /// `conflicts` is not empty, which is what a squash leaves instead of an
    /// operation.
    Squashed { conflicts: Vec<GitPath> },
    /// The source was already contained in `HEAD`.
    UpToDate,
}

/// What [`merge`] did, and what Git said about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergeReport {
    pub outcome: MergeOutcome,
    pub autostash: Autostash,
    /// Git's own lines worth showing: `Auto-merging`, every `CONFLICT`, the
    /// strategy's summary and the file changes, hints included. Stdout first,
    /// then stderr; at most [`MAX_SAID_LINES`] lines and [`MAX_SAID_BYTES`] bytes.
    pub said: Vec<String>,
}

impl MergeReport {
    /// Whether Git left the merge waiting for the person: conflicts to resolve,
    /// or a resolution to commit. An autostash of such a merge stays with Git
    /// until the operation is finished or aborted.
    fn waiting(&self) -> bool {
        match &self.outcome {
            MergeOutcome::Stopped { .. } | MergeOutcome::NotCommitted => true,
            MergeOutcome::Squashed { conflicts } => !conflicts.is_empty(),
            MergeOutcome::FastForwarded { .. }
            | MergeOutcome::Merged { .. }
            | MergeOutcome::UpToDate => false,
        }
    }
}

/// Merges `request`'s source into the current branch of the worktree at `root`.
///
/// The source reaches Git as a full commit id behind a `--`, never as the name
/// the person typed. What the merge did is read from `HEAD` before and after,
/// from the unmerged paths of the index and from what Git printed, not from its
/// exit status: a merge that stopped on conflicts is [`MergeOutcome::Stopped`]
/// with the paths, a squash that stopped is [`MergeOutcome::Squashed`] with them
/// and no operation to continue, and a merge Git refused — local changes in the
/// way, an impossible `--ff-only`, histories it will not merge — is
/// [`MergeError::Refused`] with Git's words, `HEAD` and the index untouched.
pub fn merge(root: &Path, request: &MergeRequest) -> Result<MergeReport, MergeError> {
    let source = resolve(root, &request.source, "merge source")?;
    let before = head(root)?;
    if before.is_none() {
        return Err(MergeError::Options(UNBORN.to_string()));
    }
    let args = merge_args(request, &source);
    let output = run_git_any(root, args, &[])?;
    let said = said(&output.stdout, &output.stderr);
    let after = head(root)?;
    let mut report = merge_report(root, request, &before, &after, &output, &said)?;
    if request.autostash {
        settle_autostash(root, &mut report)?;
    }
    Ok(report)
}

/// The arguments of the merge itself. `--ff`, `--no-ff` and `--ff-only` are
/// always named, as is the autostash, so nothing in the repository's
/// configuration decides what a request asked for. A message that is blank is
/// not passed at all, so Git's own is used.
fn merge_args(request: &MergeRequest, source: &CommitHash) -> Vec<OsString> {
    let message = request
        .message
        .as_deref()
        .map(str::trim)
        .filter(|message| !message.is_empty());
    let mut args: Vec<OsString> = vec!["merge".into(), "--no-edit".into()];
    let strategy = match request.mode {
        MergeMode::MergeCommit | MergeMode::NoCommit | MergeMode::Squash => "--ff",
        MergeMode::NoFastForward => "--no-ff",
        MergeMode::FastForwardOnly => "--ff-only",
    };
    args.push(strategy.into());
    if request.mode == MergeMode::Squash {
        args.push("--squash".into());
    }
    if request.mode == MergeMode::NoCommit {
        args.push("--no-commit".into());
    }
    if let Some(message) = message {
        // `-m` takes the next argument whole, whatever it starts with.
        args.push("-m".into());
        args.push(message.into());
    }
    if request.allow_unrelated {
        args.push("--allow-unrelated-histories".into());
    }
    args.push(if request.autostash {
        "--autostash".into()
    } else {
        "--no-autostash".into()
    });
    args.push("--".into());
    args.push(source.0.clone().into());
    args
}

/// Reads what a merge did from the repository and from Git's words.
fn merge_report(
    root: &Path,
    request: &MergeRequest,
    before: &Option<CommitHash>,
    after: &Option<CommitHash>,
    output: &Output,
    said: &[String],
) -> Result<MergeReport, MergeError> {
    let autostash = sync_ops::autostash_from(said);
    let report = |outcome| MergeReport {
        outcome,
        autostash,
        said: said.to_vec(),
    };
    let saids = |needle: &str| said.iter().any(|line| line.contains(needle));
    let conflicts = ongoing::conflicts(root)?;
    let paths = || {
        conflicts
            .iter()
            .map(|conflict| conflict.path.clone())
            .collect::<Vec<_>>()
    };
    let stopped = matches!(
        ongoing::probe(root)?,
        Progress::Running(ongoing) if matches!(ongoing.operation, Operation::Merge { .. })
    );
    if !conflicts.is_empty() {
        let outcome = if request.mode == MergeMode::Squash {
            MergeOutcome::Squashed { conflicts: paths() }
        } else {
            MergeOutcome::Stopped { conflicts: paths() }
        };
        return Ok(report(outcome));
    }
    if output.status.success() {
        // A squash leaves nothing to continue and says so; a merge that stopped
        // before committing leaves MERGE_HEAD for the operation strip.
        let outcome = if saids("Already up to date") {
            MergeOutcome::UpToDate
        } else if saids("Squash commit -- not updating HEAD") {
            MergeOutcome::Squashed {
                conflicts: Vec::new(),
            }
        } else if stopped {
            MergeOutcome::NotCommitted
        } else if let (Some(from), Some(to)) = (before, after) {
            if from == to {
                return Err(MergeError::Git(GitFailure::new(
                    MERGE_COMMAND,
                    format!(
                        "Git said nothing that names what became of the merge: {}",
                        words(&output.stdout, &output.stderr)
                    ),
                )));
            }
            if parents(root, to)? > 1 {
                MergeOutcome::Merged { oid: to.clone() }
            } else {
                MergeOutcome::FastForwarded {
                    from: from.clone(),
                    to: to.clone(),
                }
            }
        } else {
            return Err(MergeError::Git(GitFailure::new(
                MERGE_COMMAND,
                "HEAD named no commit after the merge",
            )));
        };
        return Ok(report(outcome));
    }
    // A hook that declined the merge commit leaves the merge staged, waiting.
    if stopped {
        return Ok(report(MergeOutcome::NotCommitted));
    }
    let text = words(&output.stdout, &output.stderr);
    if before == after {
        return Err(MergeError::Refused {
            command: MERGE_COMMAND,
            stderr: text,
        });
    }
    Err(MergeError::Git(GitFailure::new(
        MERGE_COMMAND,
        format!("the merge failed after it had changed something: {text}"),
    )))
}

/// Puts an autostash report right from the repository once Git is done. A merge
/// that waits for the person keeps its autostash with Git, said or not; a merge
/// that finished with nothing unmerged put the changes back, whatever Git called
/// that; and paths left unmerged by a merge that did not stop on them are the
/// autostash's own conflict.
fn settle_autostash(root: &Path, report: &mut MergeReport) -> Result<(), MergeError> {
    if report.autostash == Autostash::Applied || report.autostash == Autostash::Conflict {
        return Ok(());
    }
    if report.waiting() {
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

/// What a rebase is asked to do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RebaseRequest {
    /// The commit replayed onto: a branch, a tag, `HEAD~2` or an object id,
    /// resolved to a full commit id before anything else.
    pub onto: String,
    /// The branch whose commits are replayed; `None` means the current branch. A
    /// detached `HEAD` is allowed only for the current branch.
    pub branch: Option<String>,
    /// Local changes are stashed before the rebase and put back after it, by Git's
    /// own `--autostash`.
    pub autostash: bool,
    /// Branches pointing inside the replayed range move with it, by Git's
    /// `--update-refs` (Git 2.38 or newer).
    pub update_refs: bool,
}

/// One commit as a rebase would replay it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Replay {
    pub oid: CommitHash,
    /// Abbreviated the way Git abbreviates it here.
    pub short: String,
    pub subject: String,
    /// The paths that would stay conflicted, as far as `merge-tree` says.
    pub conflicts: Vec<GitPath>,
    /// Why not even a prediction could be made, when that is so: a root commit,
    /// which has no parent to try it from, or Git's words.
    pub unknown: Option<String>,
}

/// What a rebase would do, commit by commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebasePreview {
    /// The commit replayed onto, as it was asked for.
    pub onto: String,
    /// The same commit abbreviated the way Git abbreviates it here.
    pub onto_short: String,
    /// The branch being rebased, or `HEAD` while detached.
    pub branch: String,
    /// The commits of `<onto>..<branch>`, oldest first: what a rebase replays.
    /// While `up_to_date` is set it replays none of them, since they are on
    /// `onto` already.
    pub commits: Vec<Replay>,
    /// Git would say the branch is up to date: `onto` is already part of its
    /// history, so nothing would be replayed.
    pub up_to_date: bool,
}

/// Asks Git what rebasing the branch of `request` onto its `onto` would do,
/// without changing anything.
///
/// `onto` is resolved to a full commit id first, and a `branch` that is not the
/// current one has to be a valid name of an existing branch, so no name reaches
/// Git unresolved. Each commit is tried against `onto` on its own — a
/// prediction, not the rebase — and one that could not even be tried says why
/// in [`Replay::unknown`].
pub fn preview_rebase(root: &Path, request: &RebaseRequest) -> Result<RebasePreview, MergeError> {
    let onto = resolve(root, &request.onto, "rebase base")?;
    let current = current_branch(root)?;
    let subject = rebase_subject(root, request, current.as_deref())?;
    let commits = commits_between(root, &onto, &subject.head)?;
    let described = describe(root, std::iter::once(&onto).chain(commits.iter()))?;
    let short = |oid: &CommitHash| {
        described
            .get(&oid.0)
            .map_or_else(|| oid.short().to_string(), |(short, _)| short.clone())
    };
    let up_to_date = merge_base(root, &onto, &subject.head)?.as_ref() == Some(&onto);
    let mut replays = Vec::new();
    for oid in &commits {
        let parent = parent_of(root, oid)?;
        let (conflicts, unknown) = match &parent {
            Some(parent) => merge_tree(root, Some(parent), false, &onto, oid)?,
            None => (
                Vec::new(),
                Some(format!(
                    "{} has no parent, so there is no base to try it against",
                    short(oid)
                )),
            ),
        };
        replays.push(Replay {
            oid: oid.clone(),
            short: short(oid),
            subject: described
                .get(&oid.0)
                .map_or_else(String::new, |(_, subject)| subject.clone()),
            conflicts,
            unknown,
        });
    }
    Ok(RebasePreview {
        onto: request.onto.clone(),
        onto_short: short(&onto),
        branch: subject.name,
        commits: replays,
        up_to_date,
    })
}

/// What a rebase did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RebaseOutcome {
    /// The commits were replayed: `from` is where the branch was, `to` where it
    /// is now, and `rebased` how many commits `<onto>..<branch>` named before —
    /// `0` when the branch only fast-forwarded.
    Finished {
        from: CommitHash,
        to: CommitHash,
        rebased: usize,
    },
    /// The branch was already based on `onto`.
    UpToDate,
    /// Git stopped on these unmerged paths; the operation strip takes over.
    Stopped { conflicts: Vec<GitPath> },
}

/// What [`rebase`] did, and what Git said about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebaseReport {
    pub outcome: RebaseOutcome,
    pub autostash: Autostash,
    /// Git's own lines worth showing, the `Rebasing (2/5)` progress included:
    /// stdout first, then stderr, capped as a merge report's are.
    pub said: Vec<String>,
}

/// Rebases the branch of `request` onto its `onto` in the worktree at `root`.
///
/// `onto` reaches Git as a full commit id and the branch, when it is not the
/// current one, as a name that has to exist as `refs/heads/<name>`; Git checks
/// that branch out first, so afterwards it is the current branch. A rebase that
/// stopped on a conflict is [`RebaseOutcome::Stopped`] with the paths, read from
/// the index and from the state Git keeps, never from an exit status. One that
/// could not start — unstaged changes and no autostash — is
/// [`MergeError::Refused`] with Git's words and the branch where it was.
pub fn rebase(root: &Path, request: &RebaseRequest) -> Result<RebaseReport, MergeError> {
    let onto = resolve(root, &request.onto, "rebase base")?;
    let current = current_branch(root)?;
    let subject = rebase_subject(root, request, current.as_deref())?;
    let from = subject.head.clone();
    let rebased = commits_between(root, &onto, &from)?.len();
    let args = rebase_args(request, &onto, &subject);
    let output = run_git_any(root, args, &[])?;
    let said = said(&output.stdout, &output.stderr);
    let to = ref_head(root, &subject.reference)?.ok_or_else(|| {
        MergeError::Unknown(format!(
            "{} named no commit after the rebase",
            subject.reference
        ))
    })?;
    let mut report = rebase_report(root, &from, &to, rebased, &output, &said)?;
    if request.autostash {
        settle_rebase_autostash(root, &mut report)?;
    }
    Ok(report)
}

/// The branch a rebase is about: its name for the report, the ref that holds
/// its commit, and whether Git has to check it out first.
struct Subject {
    /// The short branch name, or `HEAD` while detached.
    name: String,
    /// `refs/heads/<name>`, or `HEAD` while detached.
    reference: String,
    /// The branch is not the current one, so it is passed to Git and checked out.
    switch: bool,
    head: CommitHash,
}

/// Reads the branch a rebase is about, refusing what must not reach Git: a name
/// that is empty, starts with `-`, is a full ref name or is no valid branch
/// name, and one that is no branch of this repository. A branch asked for by
/// name that is the current one is not passed to Git at all, exactly as if it
/// had not been named.
fn rebase_subject(
    root: &Path,
    request: &RebaseRequest,
    current: Option<&str>,
) -> Result<Subject, MergeError> {
    if let Some(branch) = request.branch.as_deref() {
        if branch.trim().is_empty() {
            return Err(MergeError::Options(EMPTY_BRANCH.to_string()));
        }
        if branch.starts_with('-') {
            return Err(MergeError::Options(format!(
                "{branch:?} starts with `-`, so it is not a branch name this client hands to Git; \
                 no Git command was run"
            )));
        }
        // `git rebase` takes a full ref name as any revision, and detaches HEAD
        // to it; the short name is what keeps the branch attached.
        if branch.starts_with("refs/") {
            return Err(MergeError::Options(format!(
                "{branch:?} is a full ref name, and Git would detach HEAD to rebase it; name the \
                 branch by its short name instead; no Git command was run"
            )));
        }
        check_name(root, branch)
            .map_err(|error| MergeError::Options(format!("{branch:?}: {error}")))?;
        if !branch_exists(root, branch)? {
            return Err(MergeError::Unknown(format!(
                "Git has no branch called {branch:?} in this repository; nothing was run"
            )));
        }
        let head = ref_head(root, &format!("refs/heads/{branch}"))?
            .ok_or_else(|| MergeError::Unknown(format!("Git has no branch called {branch:?}")))?;
        return Ok(Subject {
            name: branch.to_string(),
            reference: format!("refs/heads/{branch}"),
            switch: current != Some(branch),
            head,
        });
    }
    let head = head(root)?.ok_or_else(|| MergeError::Options(NO_HEAD.to_string()))?;
    Ok(match current {
        Some(name) => Subject {
            name: name.to_string(),
            reference: format!("refs/heads/{name}"),
            switch: false,
            head,
        },
        // A detached `HEAD` is rebased as it stands; nothing is checked out.
        None => Subject {
            name: "HEAD".to_string(),
            reference: "HEAD".to_string(),
            switch: false,
            head,
        },
    })
}

/// The arguments of the rebase itself. The autostash is always named, so
/// `rebase.autoStash` in the repository's configuration never decides.
fn rebase_args(request: &RebaseRequest, onto: &CommitHash, subject: &Subject) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["rebase".into()];
    args.push(if request.autostash {
        "--autostash".into()
    } else {
        "--no-autostash".into()
    });
    if request.update_refs {
        args.push("--update-refs".into());
    }
    args.push("--".into());
    args.push(onto.0.clone().into());
    if subject.switch {
        // The short name, which passed `git check-ref-format --branch` and
        // exists as `refs/heads/<name>`: a full ref name here would leave
        // `HEAD` detached.
        args.push(subject.name.clone().into());
    }
    args
}

/// Reads what a rebase did from the repository and from Git's words.
fn rebase_report(
    root: &Path,
    from: &CommitHash,
    to: &CommitHash,
    rebased: usize,
    output: &Output,
    said: &[String],
) -> Result<RebaseReport, MergeError> {
    let autostash = sync_ops::autostash_from(said);
    let report = |outcome| RebaseReport {
        outcome,
        autostash,
        said: said.to_vec(),
    };
    let stopped = matches!(
        ongoing::probe(root)?,
        Progress::Running(ongoing) if matches!(ongoing.operation, Operation::Rebase(_))
    );
    if stopped {
        return Ok(report(RebaseOutcome::Stopped {
            conflicts: ongoing::conflicts(root)?
                .into_iter()
                .map(|conflict| conflict.path)
                .collect(),
        }));
    }
    if output.status.success() {
        if from == to || said.iter().any(|line| line.contains("is up to date")) {
            return Ok(report(RebaseOutcome::UpToDate));
        }
        return Ok(report(RebaseOutcome::Finished {
            from: from.clone(),
            to: to.clone(),
            rebased,
        }));
    }
    let text = words(&output.stdout, &output.stderr);
    if from == to {
        return Err(MergeError::Refused {
            command: REBASE_COMMAND,
            stderr: text,
        });
    }
    Err(MergeError::Git(GitFailure::new(
        REBASE_COMMAND,
        format!("the rebase failed after it had changed something: {text}"),
    )))
}

/// Puts a rebase's autostash report right once Git is done, as a merge's: a
/// rebase that stopped keeps the stashed changes until it is finished or
/// aborted, and one that finished either put them back or left the paths of
/// them unmerged.
fn settle_rebase_autostash(root: &Path, report: &mut RebaseReport) -> Result<(), MergeError> {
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

/// One side of a conflict, in Git's own terms: ours is the branch merged into or
/// rebased onto, theirs is what came in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Ours,
    Theirs,
}

impl Side {
    /// The side as a sentence names it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ours => "ours",
            Self::Theirs => "theirs",
        }
    }

    /// The flag `git checkout` and `git restore` take for this side.
    pub fn flag(self) -> &'static str {
        match self {
            Self::Ours => "--ours",
            Self::Theirs => "--theirs",
        }
    }

    /// The version of `conflict` this side holds, `None` when that side deleted
    /// the path.
    fn version(self, conflict: &Conflict) -> Option<&Version> {
        match self {
            Self::Ours => conflict.ours.as_ref(),
            Self::Theirs => conflict.theirs.as_ref(),
        }
    }
}

/// What taking one side whole would do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SideEffects {
    /// Paths whose file that side's version would overwrite, then be staged.
    pub updated: Vec<GitPath>,
    /// Paths that side deleted, so the file would be removed — a deletion on
    /// both sides is one of these for either side.
    pub deleted: Vec<GitPath>,
    /// Paths asked for that nothing would be done to, each with the reason.
    pub skipped: Vec<(GitPath, String)>,
}

/// Says what [`take_side`] would do to `paths` with `side`, changing nothing.
///
/// Every path passes [`writes::check_paths`] first, and an empty selection is
/// refused. The unmerged paths are read when this is asked, so a path that was
/// resolved since the conflict list was drawn is in [`SideEffects::skipped`]
/// with that reason, and so is one with index stages beyond the three a
/// two-sided merge leaves, which this client does not resolve by side.
pub fn side_effects(root: &Path, paths: &[GitPath], side: Side) -> Result<SideEffects, MergeError> {
    check_paths(paths).map_err(|failure| MergeError::Options(failure.stderr))?;
    if paths.is_empty() {
        return Err(MergeError::Options(
            "No path was selected; no Git command was run".to_string(),
        ));
    }
    let conflicts = ongoing::conflicts(root)?;
    let mut effects = SideEffects::default();
    for path in paths {
        let Some(conflict) = conflicts.iter().find(|conflict| conflict.path == *path) else {
            effects.skipped.push((
                path.clone(),
                "is not unmerged any more, so there is nothing to take from either side"
                    .to_string(),
            ));
            continue;
        };
        if conflict.extra_stages > 0 {
            effects.skipped.push((
                path.clone(),
                format!(
                    "has {} index stages beyond the three a two-sided merge leaves, which this \
                     client does not resolve by side",
                    conflict.extra_stages
                ),
            ));
            continue;
        }
        if side.version(conflict).is_some() {
            effects.updated.push(path.clone());
        } else {
            effects.deleted.push(path.clone());
        }
    }
    Ok(effects)
}

/// What [`take_side`] did.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SideReport {
    /// Paths whose file now holds that side's version, staged.
    pub updated: Vec<GitPath>,
    /// Paths removed, file and all, and so resolved.
    pub deleted: Vec<GitPath>,
    /// Paths nothing was done to, each with the reason: a path that is not
    /// unmerged, or Git's words for a path it refused.
    pub failed: Vec<(GitPath, String)>,
}

/// Resolves `paths` of the worktree at `root` with `side`'s version, whole.
///
/// The conflicts are read again here, so nothing acts on a path that is no
/// longer unmerged. A path that side has is written into the working tree with
/// `git checkout --ours|--theirs` and then staged, which resolves it; a path
/// that side deleted is removed with `git rm --quiet --force`, which deletes the
/// file and resolves it — forced, and a deletion, only because
/// [`side_effects`] shows the person that file would go. Paths reach Git as
/// NUL-separated bytes on stdin, never as arguments. Git refuses a whole batch
/// at once, so a refused batch is tried path by path to report which ones Git's
/// words belong to.
pub fn take_side(root: &Path, paths: &[GitPath], side: Side) -> Result<SideReport, MergeError> {
    let effects = side_effects(root, paths, side)?;
    let mut report = SideReport {
        failed: effects.skipped,
        ..SideReport::default()
    };
    let (updated, refused) = resolve_paths(
        root,
        &effects.updated,
        "checkout",
        RESOLVE_COMMAND,
        &[side.flag()],
    )?;
    report.failed.extend(refused);
    if !updated.is_empty() {
        writes::write(root, &WriteRequest::Stage(updated.clone()))?;
    }
    report.updated = updated;
    let (deleted, refused) = resolve_paths(
        root,
        &effects.deleted,
        "rm",
        REMOVE_COMMAND,
        &["--quiet", "--force"],
    )?;
    report.failed.extend(refused);
    report.deleted = deleted;
    Ok(report)
}

/// Paths Git refused, each with what it said about that one path.
type Refusals = Vec<(GitPath, String)>;

/// Runs one pathspec command for `paths`, then path by path when Git refused
/// the batch: the paths it did resolve, and the ones it refused with Git's
/// words, which name `command` as the failure shows it.
fn resolve_paths(
    root: &Path,
    paths: &[GitPath],
    command: &str,
    shown: &'static str,
    flags: &[&str],
) -> Result<(Vec<GitPath>, Refusals), MergeError> {
    if paths.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let run = |paths: &[GitPath]| {
        let args = pathspec_args(command, flags);
        let input = pathspec_input(shown, paths)?;
        run_git(root, args, &[0], &input)
    };
    if run(paths).is_ok() {
        return Ok((paths.to_vec(), Vec::new()));
    }
    let mut done = Vec::new();
    let mut refused = Vec::new();
    for path in paths {
        match run(std::slice::from_ref(path)) {
            Ok(_) => done.push(path.clone()),
            Err(failure) => refused.push((path.clone(), failure.stderr)),
        }
    }
    Ok((done, refused))
}

/// The working-tree file of a conflicted path as Git left it, with the conflict
/// markers in it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConflictFile {
    pub bytes: Vec<u8>,
    /// How large the file is, which is never more than the limit it was read
    /// under.
    pub size: u64,
}

/// What one read of a conflicted path's content found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileRead {
    /// The bytes, never more than the limit asked for.
    Present(ConflictFile),
    /// There is no regular file there: a side deleted the path, or it is a
    /// directory, a symlink or a submodule.
    Missing,
    /// The file is larger than the limit; nothing of it was read.
    TooLarge { size: u64 },
}

impl FileRead {
    fn from_blob(read: BlobRead) -> Self {
        match read {
            BlobRead::Present { bytes, size } => Self::Present(ConflictFile { bytes, size }),
            BlobRead::Missing => Self::Missing,
            BlobRead::TooLarge { size } => Self::TooLarge { size },
        }
    }
}

/// Reads the file `path` of the worktree at `root` as Git left it after the
/// merge, cut at `limit` bytes.
///
/// That file holds whatever the merge wrote — conflict markers and all, or one
/// side's whole content — so it is what the merge editor starts from. A path
/// with no file on disk is [`FileRead::Missing`] rather than a failure, since a
/// deleting side leaves exactly that; the size is measured before a byte is
/// read, so a file past the limit costs one `stat`.
pub fn read_conflict_file(
    root: &Path,
    path: &GitPath,
    limit: usize,
) -> Result<FileRead, MergeError> {
    Ok(FileRead::from_blob(worktree_blob(root, path, limit)?))
}

/// Reads one side's version of a conflicted path, or the common ancestor's: the
/// blob the index holds at that stage, cut at `limit` bytes.
///
/// The stage comes from the conflict list, so the version read is the one the
/// editor was shown. Its size is asked of Git before the blob is, and the two
/// are checked against each other. A submodule has no blob in this repository
/// and reads as [`FileRead::Missing`]; a symlink's blob holds the path it names.
pub fn read_version(root: &Path, version: &Version, limit: usize) -> Result<FileRead, MergeError> {
    if version.mode == "160000" {
        return Ok(FileRead::Missing);
    }
    if !is_full_oid(&version.oid.0) {
        return Err(MergeError::Unknown(format!(
            "the index holds {} for one side of the conflict, which is not a full object id",
            version.oid.0
        )));
    }
    Ok(FileRead::from_blob(object_blob(
        root,
        &version.oid.0,
        limit,
    )?))
}

/// What saving one resolution did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Resolution {
    pub path: GitPath,
    /// How many paths are still unmerged after this one was staged.
    pub remaining: usize,
}

/// Writes the resolution of one conflicted path into the working tree and stages
/// it, in the worktree at `root`.
///
/// `expected` is what the editor loaded, so a file that changed since — another
/// tool, another window, Git itself — is [`MergeError::Changed`] and nothing is
/// written. The path has to be unmerged still, so a resolution is never saved
/// over a path that was settled elsewhere. The bytes are written in place, which
/// keeps the mode the file had, and a file that was deleted comes back as a
/// regular file, since Git stages the mode the file has on disk. Staging is what
/// resolves the path, and it goes through [`super::writes::write`].
pub fn save_resolution(
    root: &Path,
    path: &GitPath,
    bytes: &[u8],
    expected: &[u8],
) -> Result<Resolution, MergeError> {
    check_paths(std::slice::from_ref(path))
        .map_err(|failure| MergeError::Options(failure.stderr))?;
    refuse_outside_worktree(SAVE_COMMAND, path)?;
    if !ongoing::conflicts(root)?
        .iter()
        .any(|conflict| conflict.path == *path)
    {
        return Err(MergeError::Options(format!(
            "{path} is not unmerged any more, so there is no resolution to save; nothing was \
             written"
        )));
    }
    let file = root.join(path.to_os_string());
    let mut missing = false;
    let current = match fs::read(&file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            missing = true;
            Vec::new()
        }
        Err(error) => return Err(file_failure(SAVE_COMMAND, error)),
    };
    if current != expected {
        return Err(MergeError::Changed(path.clone()));
    }
    if bytes.len() > MAX_BLOB_BYTES {
        return Err(MergeError::Options(format!(
            "{path} resolved to {} bytes, more than the {MAX_BLOB_BYTES} this client writes at \
             once; nothing was written",
            bytes.len()
        )));
    }
    if missing && let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|error| file_failure(SAVE_COMMAND, error))?;
    }
    fs::write(&file, bytes).map_err(|error| file_failure(SAVE_COMMAND, error))?;
    writes::write(root, &WriteRequest::Stage(vec![path.clone()]))?;
    Ok(Resolution {
        path: path.clone(),
        remaining: ongoing::conflicts(root)?.len(),
    })
}

/// A file-system error as this module reports one: the command that could not
/// be answered, and what the file system said.
fn file_failure(command: &'static str, error: io::Error) -> MergeError {
    MergeError::Git(GitFailure::new(command, error.to_string()))
}

/// Which external merge tool the repository's configuration names.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MergetoolConfig {
    /// `merge.guitool`, the tool `git mergetool --gui` prefers.
    pub gui: Option<String>,
    /// `merge.tool`.
    pub tool: Option<String>,
}

/// Reads `merge.guitool` and `merge.tool` of the worktree at `root`; an unset
/// key is `None`, and a key Git cannot read is a failure.
pub fn mergetool_config(root: &Path) -> Result<MergetoolConfig, MergeError> {
    Ok(MergetoolConfig {
        gui: optional(root, ["config", "--get", "merge.guitool"])?,
        tool: optional(root, ["config", "--get", "merge.tool"])?,
    })
}

/// What running the external merge tool did, read from the repository afterwards.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergetoolReport {
    /// The tool that ran, as the configuration named it.
    pub tool: String,
    /// What Git and the tool printed, trimmed and capped.
    pub said: String,
    /// The path is no longer unmerged: `git mergetool` staged it, which it does
    /// as soon as the tool exits 0 under `trustExitCode`, markers or not.
    pub staged_by_git: bool,
    /// The file still holds conflict markers.
    pub markers_left: bool,
}

/// Runs the external merge tool of the worktree at `root` on `path`.
///
/// The configuration is read first: with neither `merge.tool` nor — for `gui` —
/// `merge.guitool` set, [`MergeError::NotConfigured`] says so, because Git would
/// print a message and then run whatever tool it found. `gui` asks for
/// `merge.guitool` and falls back to `merge.tool`, as Git's `--gui` does. The
/// path is the one thing that reaches Git as an argument here, behind a `--`,
/// because `git mergetool` reads no pathspec file; a path starting with `-` is
/// refused for that reason. The tool may take as long as it takes — no timeout,
/// no cancel — and what it did is read afterwards from the file and the index:
/// the exit status is no proof of a resolution.
pub fn run_mergetool(
    root: &Path,
    path: &GitPath,
    gui: bool,
) -> Result<MergetoolReport, MergeError> {
    check_paths(std::slice::from_ref(path))
        .map_err(|failure| MergeError::Options(failure.stderr))?;
    if path.as_bytes().first() == Some(&b'-') {
        return Err(MergeError::Options(format!(
            "{path:?} starts with `-`, so it cannot be handed to git mergetool as an argument; \
             no Git command was run"
        )));
    }
    let config = mergetool_config(root)?;
    let tool = if gui {
        config.gui.or(config.tool)
    } else {
        config.tool
    };
    let Some(tool) = tool else {
        return Err(MergeError::NotConfigured(NO_MERGETOOL.to_string()));
    };
    if !ongoing::conflicts(root)?
        .iter()
        .any(|conflict| conflict.path == *path)
    {
        return Err(MergeError::Options(format!(
            "{path} is not unmerged any more, so there is nothing for the merge tool to do; no \
             Git command was run"
        )));
    }
    let mut args: Vec<OsString> = vec!["mergetool".into()];
    if gui {
        args.push("--gui".into());
    }
    args.push("--no-prompt".into());
    args.push("--".into());
    args.push(path.to_os_string());
    // Any exit status means Git ran to the end; the repository says what it did.
    let output = run_git_any(root, args, &[])?;
    let staged_by_git = !ongoing::conflicts(root)?
        .iter()
        .any(|conflict| conflict.path == *path);
    Ok(MergetoolReport {
        tool,
        said: spoken(&output.stdout, &output.stderr),
        staged_by_git,
        markers_left: markers_in_file(root, path)?,
    })
}

/// Whether the file `path` of the worktree at `root` holds conflict markers. The
/// file is read in chunks and never held whole, so the answer is the same for a
/// file of any size; a file that is not there holds none.
fn markers_in_file(root: &Path, path: &GitPath) -> Result<bool, MergeError> {
    refuse_outside_worktree(READ_COMMAND, path)?;
    let file = root.join(path.to_os_string());
    let mut opened = match fs::File::open(&file) {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(file_failure(READ_COMMAND, error)),
    };
    Ok(markers_in(&mut opened).unwrap_or(false))
}

/// Whether `bytes` hold a conflict region as Git writes it: a line starting with
/// `<<<<<<< ` (seven characters and a space), closed by a line that is exactly
/// `=======`, then a line starting with `>>>>>>> `. The `||||||| ` section of the
/// diff3 styles sits inside that region and changes nothing, and a marker-like
/// line inside a region is content: the first `=======` after `<<<<<<<` is the
/// end of ours. A region that is never closed is not reported as one — the
/// answer is `false` rather than a guess — and a line ending in CRLF counts.
pub fn has_conflict_markers(bytes: &[u8]) -> bool {
    let mut reader: &[u8] = bytes;
    markers_in(&mut reader).unwrap_or(false)
}

const OURS_MARKER: &[u8] = b"<<<<<<< ";
const SEPARATOR: &[u8] = b"=======";
const THEIRS_MARKER: &[u8] = b">>>>>>> ";

/// A line longer than this is content, not a marker: no marker line is longer
/// than a label.
const MAX_MARKER_LINE: usize = 4096;

/// Where a line falls relative to a conflict region.
#[derive(Clone, Copy, PartialEq)]
enum Region {
    Outside,
    Ours,
    Theirs,
}

/// Reads `reader` line by line for a conflict region, keeping at most one line
/// in memory and only the first [`MAX_MARKER_LINE`] bytes of that.
fn markers_in(reader: &mut impl Read) -> io::Result<bool> {
    let mut region = Region::Outside;
    let mut line: Vec<u8> = Vec::new();
    let mut overlong = false;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        for &byte in &buffer[..read] {
            if byte == b'\n' {
                if region_step(&mut region, &line, overlong) {
                    return Ok(true);
                }
                line.clear();
                overlong = false;
            } else if !overlong {
                if line.len() < MAX_MARKER_LINE {
                    line.push(byte);
                } else {
                    overlong = true;
                }
            }
        }
    }
    // A last line without a newline counts as a line.
    Ok(region_step(&mut region, &line, overlong))
}

/// Feeds one line to the region state: `true` once a region is closed.
fn region_step(region: &mut Region, line: &[u8], overlong: bool) -> bool {
    if overlong {
        return false;
    }
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    match region {
        Region::Outside => {
            if line.starts_with(OURS_MARKER) {
                *region = Region::Ours;
            }
            false
        }
        Region::Ours => {
            if line == SEPARATOR {
                *region = Region::Theirs;
            }
            false
        }
        Region::Theirs => line.starts_with(THEIRS_MARKER),
    }
}

/// Why a merge, a rebase or a conflict resolution did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MergeError {
    /// The request was refused before Git ran, or names something this client
    /// will not hand over: the sentence is shown as it is.
    Options(String),
    /// A name resolves to no commit, or to something that is not one: Git's words
    /// for it, and never a prediction in their place.
    Unknown(String),
    /// Git ran and refused, and changed nothing: `HEAD` and the index are as
    /// they were. What Git said, and the command that said it.
    Refused {
        command: &'static str,
        stderr: String,
    },
    /// The file changed since the merge editor loaded it; nothing was written.
    Changed(GitPath),
    /// No external merge tool is configured, with what to do about it.
    NotConfigured(String),
    /// Anything else Git failed at.
    Git(GitFailure),
}

impl fmt::Display for MergeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Options(reason) => write!(formatter, "{reason}"),
            Self::Unknown(reason) => write!(formatter, "{reason}"),
            Self::Refused { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Changed(path) => write!(
                formatter,
                "{path} changed since the merge editor read it; nothing was written"
            ),
            Self::NotConfigured(guidance) => write!(formatter, "{guidance}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for MergeError {}

impl From<GitFailure> for MergeError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Resolves a name the person typed to a full commit id, or says why it is not
/// one: an empty name and one starting with `-` are refused before Git runs, and
/// a name Git does not know comes back as Git's own words.
fn resolve(root: &Path, name: &str, role: &str) -> Result<CommitHash, MergeError> {
    if name.trim().is_empty() {
        return Err(MergeError::Options(format!(
            "The {role} is named by a branch, a tag or a commit id, and this name is empty; no \
             Git command was run"
        )));
    }
    if name.starts_with('-') {
        return Err(MergeError::Options(format!(
            "{name:?} starts with `-`, so it is not a {role} this client hands to Git; no Git \
             command was run"
        )));
    }
    let named = format!("{name}^{{commit}}");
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
    let oid = line(&output.stdout);
    if is_full_oid(&oid) {
        return Ok(CommitHash(oid));
    }
    let words = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(MergeError::Unknown(if words.is_empty() {
        format!("Git knows no commit called {name:?}; nothing was run")
    } else {
        format!("Git knows no commit called {name:?}: {words}")
    }))
}

/// The current branch's short name, `None` while `HEAD` is detached.
fn current_branch(root: &Path) -> Result<Option<String>, MergeError> {
    Ok(optional(
        root,
        ["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?)
}

/// The commit `HEAD` names, `None` while the current branch is unborn.
fn head(root: &Path) -> Result<Option<CommitHash>, MergeError> {
    ref_head(root, "HEAD")
}

/// The commit a ref names, `None` when there is no such ref.
fn ref_head(root: &Path, reference: &str) -> Result<Option<CommitHash>, MergeError> {
    Ok(
        optional(root, ["rev-parse", "--verify", "--quiet", reference])?
            .map(|oid| full_oid(REF_COMMAND, &oid))
            .transpose()?,
    )
}

/// The first parent of `oid`, `None` for a root commit.
fn parent_of(root: &Path, oid: &CommitHash) -> Result<Option<CommitHash>, MergeError> {
    ref_head(root, &format!("{}^1", oid.0))
}

/// How many commits each side has that the other lacks: ahead and behind.
fn relation(
    root: &Path,
    head: &CommitHash,
    source: &CommitHash,
) -> Result<(usize, usize), MergeError> {
    let range = format!("{}...{}", head.0, source.0);
    let output = run_git(
        root,
        ["rev-list", "--left-right", "--count", range.as_str()],
        &[0],
        &[],
    )?;
    let text = String::from_utf8_lossy(&output.stdout);
    let Some((ahead, behind)) = text.trim().split_once('\t') else {
        return Err(GitFailure::new(COUNT_COMMAND, "unexpected output").into());
    };
    let count = |value: &str| {
        value
            .trim()
            .parse::<usize>()
            .map_err(|_| GitFailure::new(COUNT_COMMAND, "unexpected output"))
    };
    Ok((count(ahead)?, count(behind)?))
}

/// The commit the two are both descended from, `None` when their histories share
/// no ancestor.
fn merge_base(
    root: &Path,
    left: &CommitHash,
    right: &CommitHash,
) -> Result<Option<CommitHash>, MergeError> {
    let output = run_git(root, ["merge-base", &left.0, &right.0], &[0, 1], &[])?;
    let oid = line(&output.stdout);
    if oid.is_empty() {
        return Ok(None);
    }
    Ok(Some(full_oid(MERGE_BASE_COMMAND, &oid)?))
}

/// How many parents `oid` has: more than one means a merge commit.
fn parents(root: &Path, oid: &CommitHash) -> Result<usize, MergeError> {
    let output = run_git(
        root,
        ["rev-list", "--parents", "-1", oid.0.as_str()],
        &[0],
        &[],
    )?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .count()
        .saturating_sub(1))
}

/// The commits a rebase would replay, oldest first: `<onto>..<tip>` without the
/// merges, which a plain rebase drops.
fn commits_between(
    root: &Path,
    onto: &CommitHash,
    tip: &CommitHash,
) -> Result<Vec<CommitHash>, MergeError> {
    let range = format!("{}..{}", onto.0, tip.0);
    let output = run_git(
        root,
        ["rev-list", "--reverse", "--no-merges", range.as_str()],
        &[0],
        &[],
    )?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| full_oid(RANGE_COMMAND, line.trim()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(MergeError::Git)
}

/// Abbreviation and subject of each of `oids`, as Git describes them, keyed by
/// full id.
fn describe<'a>(
    root: &Path,
    oids: impl IntoIterator<Item = &'a CommitHash>,
) -> Result<HashMap<String, (String, String)>, MergeError> {
    let oids: Vec<&CommitHash> = oids.into_iter().collect();
    if oids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut args: Vec<OsString> = vec![
        "log".into(),
        "--no-walk=unsorted".into(),
        // A signature or a note would be printed above or below the subject.
        "--no-show-signature".into(),
        "--no-notes".into(),
        DESCRIBE_FORMAT.into(),
    ];
    args.extend(oids.iter().map(|oid| OsString::from(oid.0.clone())));
    let output = run_git(root, args, &[0], &[])?;
    Ok(described_from(&output.stdout))
}

/// Reads what `git log --no-walk=unsorted` printed: three NUL-separated fields
/// per commit, and a record with fewer is skipped rather than shifted.
fn described_from(stdout: &[u8]) -> HashMap<String, (String, String)> {
    let mut described = HashMap::new();
    for record in stdout
        .split(|byte| *byte == b'\n')
        .filter(|record| !record.is_empty())
    {
        let fields: Vec<&[u8]> = record.splitn(3, |byte| *byte == 0).collect();
        if let Some([oid, short, subject]) = fields.first_chunk::<3>() {
            described.insert(lossy(oid), (lossy(short), lossy(subject)));
        }
    }
    described
}

/// Merges `commit` into `onto` in a temporary index and reports the paths that
/// stay conflicted, with `base` standing in for the common ancestor when one is
/// named — which is how a rebase step is predicted. Exit status 0 is a clean
/// merge and 1 conflicts, as Git documents `merge-tree`; anything else leaves
/// the list empty and the reason in the second element, with Git's words.
fn merge_tree(
    root: &Path,
    base: Option<&CommitHash>,
    unrelated: bool,
    onto: &CommitHash,
    commit: &CommitHash,
) -> Result<(Vec<GitPath>, Option<String>), MergeError> {
    let mut args: Vec<OsString> = vec![
        "merge-tree".into(),
        "--write-tree".into(),
        "--name-only".into(),
    ];
    if let Some(base) = base {
        args.push(format!("--merge-base={}", base.0).into());
    }
    if unrelated {
        args.push("--allow-unrelated-histories".into());
    }
    args.push(onto.0.clone().into());
    args.push(commit.0.clone().into());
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
        ));
    }
    Ok((conflicted_paths(&output.stdout)?, None))
}

/// The conflicted paths of `git merge-tree --name-only` output: a tree id, then
/// one path per line until an empty line, then Git's messages about them.
fn conflicted_paths(stdout: &[u8]) -> Result<Vec<GitPath>, MergeError> {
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

/// What Git and a merge tool printed on both streams, trimmed and capped at
/// [`MAX_SAID_BYTES`] without splitting a character.
fn spoken(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    if !stderr.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if text.len() > MAX_SAID_BYTES {
        let mut cut = MAX_SAID_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(digit: char) -> CommitHash {
        CommitHash(digit.to_string().repeat(40))
    }

    #[test]
    fn a_region_is_opened_by_ours_and_closed_by_theirs() {
        let merge = b"one\n<<<<<<< HEAD\nmain\n=======\nside\n>>>>>>> 1a2b3c4 side\ntwo\n";
        assert!(has_conflict_markers(merge));
        // The diff3 and zdiff3 styles add the base section inside the region.
        let diff3 = b"<<<<<<< HEAD\nmain\n||||||| base\nbase\n=======\nside\n>>>>>>> side\n";
        assert!(has_conflict_markers(diff3));
        // CRLF line endings count, and a last line without a newline too.
        let crlf = b"<<<<<<< HEAD\r\nmain\r\n=======\r\n>>>>>>> side\r\n";
        assert!(has_conflict_markers(crlf));
        assert!(has_conflict_markers(
            b"<<<<<<< HEAD\nmain\n=======\n>>>>>>> side"
        ));
    }

    #[test]
    fn an_unclosed_region_is_no_conflict() {
        for bytes in [
            &b"plain\ntext\n"[..],
            b"<<<<<<< HEAD\nmain\n",
            b"<<<<<<< HEAD\nmain\n=======\nside\n",
            b"=======\nside\n>>>>>>> side\n",
            b"<<<<<<< HEAD\n",
            b">>>>>>> side\n=======\n",
        ] {
            assert!(!has_conflict_markers(bytes), "{bytes:?}");
        }
    }

    #[test]
    fn marker_like_content_inside_a_region_is_content() {
        // A side that already contained markers nests nothing: the first
        // `=======` ends ours and the next `>>>>>>>` closes the region.
        let nested = b"<<<<<<< HEAD\n<<<<<<< inner\n=======\ninner\n>>>>>>> inner\n=======\nside\n>>>>>>> side\n";
        assert!(has_conflict_markers(nested));
        // A marker without the space is text, and so is a separator with a
        // space in it.
        assert!(!has_conflict_markers(
            b"<<<<<<<HEAD\n=======\n>>>>>>> side\n"
        ));
        assert!(!has_conflict_markers(
            b"<<<<<<< HEAD\nmain\n==== ==\n>>>>>>> side\n"
        ));
    }

    #[test]
    fn binary_bytes_hold_no_region() {
        let bytes: Vec<u8> = (0..=255u8).chain(0..=255u8).collect();
        assert!(!has_conflict_markers(&bytes));
        assert!(!has_conflict_markers(b""));
        assert!(!has_conflict_markers(b"\n\n\n"));
    }

    #[test]
    fn a_line_past_the_cap_is_content_not_a_marker() {
        let mut bytes = b"<<<<<<< HEAD\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', MAX_MARKER_LINE + 1));
        bytes.extend_from_slice(b"\n=======\n>>>>>>> side\n");
        assert!(has_conflict_markers(&bytes), "the region is still closed");

        let mut overlong = std::iter::repeat_n(b'x', MAX_MARKER_LINE + 1).collect::<Vec<_>>();
        overlong.extend_from_slice(b"\n=======\n>>>>>>> side\n");
        assert!(!has_conflict_markers(&overlong), "no line opened a region");
    }

    #[test]
    fn the_markers_are_seven_characters_and_a_space() {
        assert_eq!(OURS_MARKER, b"<<<<<<< ");
        assert_eq!(THEIRS_MARKER, b">>>>>>> ");
        assert_eq!(SEPARATOR, b"=======");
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
        assert!(conflicted_paths(clean.as_bytes()).unwrap().is_empty());
        let sha256 = format!("{}\n", "c".repeat(64));
        assert!(conflicted_paths(sha256.as_bytes()).unwrap().is_empty());
        assert!(conflicted_paths(b"").is_err());
        assert!(conflicted_paths(b"not a tree\nf.txt\n").is_err());
    }

    #[test]
    fn a_description_is_looked_up_by_full_id() {
        let stdout = format!(
            "{}\0a1b2c3d\0Add f.txt\n{}\0e4f5a6b\0Subject\twith a tab",
            "a".repeat(40),
            "b".repeat(40)
        );
        let described = described_from(stdout.as_bytes());
        assert_eq!(
            described.get(&"a".repeat(40)),
            Some(&("a1b2c3d".to_string(), "Add f.txt".to_string()))
        );
        assert_eq!(
            described.get(&"b".repeat(40)),
            Some(&("e4f5a6b".to_string(), "Subject\twith a tab".to_string()))
        );
        // A record with fewer than three fields is skipped, not shifted.
        let short = described_from(format!("{}\0a1b2c3d\n", "c".repeat(40)).as_bytes());
        assert!(short.is_empty());
        assert!(described_from(b"").is_empty());
    }

    #[test]
    fn lines_are_capped_by_count_and_by_size() {
        let plain = said(
            b"Auto-merging f.txt\nCONFLICT (content): Merge conflict in f.txt\n",
            b"",
        );
        assert_eq!(
            plain,
            [
                "Auto-merging f.txt",
                "CONFLICT (content): Merge conflict in f.txt"
            ]
        );
        // Empty lines are dropped and a progress line's carriage return ends
        // it, without a newline; stderr comes after stdout.
        let progress = said(b"Rebasing (1/3)\rRebasing (2/3)\r\n\n", b"warning: x\n");
        assert_eq!(progress, ["Rebasing (1/3)", "Rebasing (2/3)", "warning: x"]);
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
        assert_eq!(words(b"Already up to date.\n", b""), "Already up to date.");
        assert_eq!(words(b"", b""), "");
    }

    #[test]
    fn spoken_is_trimmed_and_capped_on_a_character_boundary() {
        assert_eq!(spoken(b"tool said\n", b""), "tool said");
        assert_eq!(spoken(b"out\n", b"err\n"), "out\nerr");
        assert_eq!(spoken(b"", b"err\n"), "err");
        assert_eq!(spoken(b"short", b""), "short");
        // A three-byte character straddling the cap is not split: 16384 is one
        // byte into a character, so the cut falls back to the one before.
        let text = "€".repeat(MAX_SAID_BYTES / 2);
        let capped = spoken(text.as_bytes(), b"");
        assert!(capped.ends_with('…'));
        assert_eq!(capped.trim_end_matches('…').len(), MAX_SAID_BYTES - 1);
    }

    #[test]
    fn arguments_name_the_mode_and_never_the_name_that_was_typed() {
        let source = oid('a');
        let args = |request: &MergeRequest| {
            merge_args(request, &source)
                .into_iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let default = MergeRequest {
            source: "side".into(),
            ..MergeRequest::default()
        };
        assert_eq!(
            args(&default),
            [
                "merge",
                "--no-edit",
                "--ff",
                "--no-autostash",
                "--",
                source.0.as_str()
            ]
        );
        assert_eq!(
            args(&MergeRequest {
                mode: MergeMode::Squash,
                message: Some("--not an option".into()),
                allow_unrelated: true,
                autostash: true,
                ..default.clone()
            }),
            [
                "merge",
                "--no-edit",
                "--ff",
                "--squash",
                "-m",
                "--not an option",
                "--allow-unrelated-histories",
                "--autostash",
                "--",
                source.0.as_str()
            ]
        );
        assert_eq!(
            args(&MergeRequest {
                mode: MergeMode::NoFastForward,
                ..default.clone()
            })[2],
            "--no-ff"
        );
        assert_eq!(
            args(&MergeRequest {
                mode: MergeMode::FastForwardOnly,
                ..default.clone()
            })[2],
            "--ff-only"
        );
        assert_eq!(
            args(&MergeRequest {
                mode: MergeMode::NoCommit,
                ..default.clone()
            })[3],
            "--no-commit"
        );
        // A blank message is not passed at all.
        assert!(
            !args(&MergeRequest {
                message: Some("   ".into()),
                ..default
            })
            .contains(&"-m".to_string())
        );
    }

    #[test]
    fn rebase_arguments_pass_the_branch_only_when_it_is_another_one() {
        let onto = oid('b');
        let subject = |name: &str, reference: &str, switch: bool| Subject {
            name: name.into(),
            reference: reference.into(),
            switch,
            head: oid('c'),
        };
        let args = |request: &RebaseRequest, subject: &Subject| {
            rebase_args(request, &onto, subject)
                .into_iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            args(
                &RebaseRequest::default(),
                &subject("topic", "refs/heads/topic", false)
            ),
            ["rebase", "--no-autostash", "--", onto.0.as_str()]
        );
        assert_eq!(
            args(
                &RebaseRequest {
                    autostash: true,
                    update_refs: true,
                    ..RebaseRequest::default()
                },
                &subject("topic", "refs/heads/topic", true)
            ),
            [
                "rebase",
                "--autostash",
                "--update-refs",
                "--",
                onto.0.as_str(),
                "topic"
            ]
        );
    }

    #[test]
    fn only_the_waiting_outcomes_wait() {
        let waiting = |outcome| {
            MergeReport {
                outcome,
                autostash: Autostash::NotNeeded,
                said: Vec::new(),
            }
            .waiting()
        };
        assert!(waiting(MergeOutcome::NotCommitted));
        assert!(waiting(MergeOutcome::Stopped {
            conflicts: vec![GitPath::from("f.txt")]
        }));
        assert!(waiting(MergeOutcome::Squashed {
            conflicts: vec![GitPath::from("f.txt")]
        }));
        assert!(!waiting(MergeOutcome::UpToDate));
        assert!(!waiting(MergeOutcome::Squashed {
            conflicts: Vec::new()
        }));
        assert!(!waiting(MergeOutcome::Merged { oid: oid('a') }));
        assert!(!waiting(MergeOutcome::FastForwarded {
            from: oid('a'),
            to: oid('b')
        }));
    }

    #[test]
    fn every_mode_but_two_fast_forwards() {
        assert!(MergeMode::MergeCommit.fast_forwards());
        assert!(MergeMode::FastForwardOnly.fast_forwards());
        assert!(MergeMode::NoCommit.fast_forwards());
        assert!(!MergeMode::NoFastForward.fast_forwards());
        assert!(!MergeMode::Squash.fast_forwards());
    }

    #[test]
    fn a_file_read_comes_from_a_blob_read() {
        assert_eq!(
            FileRead::from_blob(BlobRead::Present {
                bytes: vec![b'x'],
                size: 1
            }),
            FileRead::Present(ConflictFile {
                bytes: vec![b'x'],
                size: 1
            })
        );
        assert_eq!(FileRead::from_blob(BlobRead::Missing), FileRead::Missing);
        assert_eq!(
            FileRead::from_blob(BlobRead::TooLarge { size: 20 }),
            FileRead::TooLarge { size: 20 }
        );
    }

    #[test]
    fn the_sides_are_named_and_flagged_as_git_names_them() {
        assert_eq!((Side::Ours.name(), Side::Ours.flag()), ("ours", "--ours"));
        assert_eq!(
            (Side::Theirs.name(), Side::Theirs.flag()),
            ("theirs", "--theirs")
        );
    }

    #[test]
    fn errors_are_one_sentence_each() {
        assert_eq!(
            MergeError::Options("nothing selected".into()).to_string(),
            "nothing selected"
        );
        assert_eq!(
            MergeError::Unknown(
                "Git knows no commit called \"x\": fatal: Needed a single revision".into()
            )
            .to_string(),
            "Git knows no commit called \"x\": fatal: Needed a single revision"
        );
        assert_eq!(
            MergeError::Refused {
                command: MERGE_COMMAND,
                stderr: "fatal: Not possible to fast-forward, aborting.".into()
            }
            .to_string(),
            format!("{MERGE_COMMAND}: fatal: Not possible to fast-forward, aborting.")
        );
        assert_eq!(
            MergeError::Changed(GitPath::from("f.txt")).to_string(),
            "f.txt changed since the merge editor read it; nothing was written"
        );
        assert_eq!(
            MergeError::NotConfigured(NO_MERGETOOL.into()).to_string(),
            NO_MERGETOOL
        );
        let failure: MergeError = GitFailure::new(MERGE_TREE_COMMAND, "x").into();
        assert_eq!(failure.to_string(), format!("{MERGE_TREE_COMMAND}: x"));
        assert!(std::error::Error::source(&failure).is_none());
    }
}
