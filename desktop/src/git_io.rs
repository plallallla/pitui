//! The only module in the desktop client that talks to Git.
//!
//! Every call blocks on child processes, so they are handed to
//! [`gpui::AppContext::background_spawn`] and never run on the UI thread. Every
//! call reads except [`run_write`], [`commit`] and [`run_ref`], the entry points
//! that change a repository: the first runs the jobs the session queued and
//! nothing else, the second commits the index with the message the user
//! finished, the third moves refs and the worktree as the session queued it.

use std::{
    fmt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::GitFailure;
use pitui_git::desktop::patch_io::{
    self, ChosenLines, CommitRange, Exported, PatchError, PatchPreview,
};
use pitui_git::desktop::{
    Action, ActionError, CommitContext, CommitError, CommitReport, CommitRequest, Comparison,
    Conflict, Details, DiffEnd, HistoryPage, InitError, InitOptions, InitReport, MAX_PATCH_BYTES,
    PatchOptions, PatchText, Progress, Refs, RepoSummary, ScanError, ScanLimits, ScanOutcome,
    Snapshot,
    bisect_ops::{self, BisectError, BisectRegions, BisectState},
    blame_ops::{self, Blame, BlameError, BlameRequest as GitBlameRequest},
    blob::{self, BlobRead},
    discard,
    discovery::Repository,
    history_ops::{
        self, FileHistory, HistoryError, HistoryRequest, LineHistory, LineHistoryError,
        LineHistoryRequest,
    },
    merge_ops::{
        self, FileRead, MergeError, MergePreview, MergeRequest, MergetoolConfig, RebasePreview,
        RebaseRequest, Side, SideEffects,
    },
    ongoing,
    pick_ops::{self, PickError, PickPreview, PickRequest, RevertRequest},
    ref_ops::{self, Deletion, RefError, Restore, SwitchError, TagDetails},
    reflog_ops::{self, ReflogEntry},
    reset_ops::{self, ResetError, ResetScope},
    search::{SearchError, SearchOutcome, SearchQuery},
    select,
    stash_ops::{
        self, ApplyOutcome, Deletion as StashDeletion, SaveOutcome, Stash, StashError, StashOptions,
    },
    stats_ops::{self, Stats, StatsError, StatsRequest as GitStatsRequest},
    todo_ops::{self, PlanRequest, TodoError, TodoPlan},
};

/// Why a selection of lines was not applied, as [`WriteFailure::Selection`]
/// carries it.
use pitui_git::desktop::select::SelectionError;

/// The patch queries of `pitui_git::desktop::patch`, under a name of their
/// own so the wrapper below can keep the obvious one.
use pitui_git::desktop::patch as patches;

use crate::bisect_dialogs::bisect_outcome;
use crate::diff_state::PatchRequest;
use crate::merge_dialogs::{merge_outcome, rebase_outcome};
use crate::patches::ExportRequest;
use crate::pick_dialogs::{PickKind, pick_outcome, reset_outcome};
use crate::ref_actions::{RefJob, RefOutcome, first_sentence, start_label};
use crate::state::{LoadRequest, PageRequest, WriteJob, plural};
use crate::todo_dialogs::todo_outcome;

/// Resolves the repository and worktree identity of `cwd`; see
/// [`pitui_git::desktop::discovery::discover`].
pub async fn discover(cwd: PathBuf) -> Result<Repository, GitFailure> {
    pitui_git::desktop::discovery::discover(&cwd)
}

/// Loads the snapshot a refresh or a repository switch asked for, listing the
/// working tree under the status options the request carries. A scope limits
/// the history to the given starting points; without one every ref is walked.
/// This is the snapshot half of [`load_with_context`].
pub async fn load(request: LoadRequest) -> Result<Snapshot, GitFailure> {
    match &request.scope {
        Some(tips) => pitui_git::desktop::scoped_snapshot_with(
            &request.target,
            tips,
            request.first_parent,
            request.limit,
            &request.status,
        ),
        None => pitui_git::desktop::snapshot_with(
            &request.target,
            request.first_parent,
            request.limit,
            &request.status,
        ),
    }
}

/// What a write could not do: a Git that failed, a selection of lines that
/// could not be applied as it was chosen, or a patch Git would not take.
///
/// A selection that failed inside its own Git call stays a selection failure:
/// the lines were what was refused, not the command, and the session clears
/// what the user chose by whether it was the file that moved under them.
#[derive(Debug)]
pub enum WriteFailure {
    /// The request reached Git and Git refused it.
    Git(GitFailure),
    /// The lines were refused before or by `git apply`.
    Selection(SelectionError),
    /// The patch was refused before anything was written, or a `git am` that
    /// failed midway and was aborted.
    Patch(PatchError),
    /// Continuing, skipping or aborting what Git has in progress did not
    /// happen; the sentence says why, in Git's words when Git said something.
    Ongoing(ActionError),
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Selection(error) => write!(formatter, "{error}"),
            Self::Patch(error) => write!(formatter, "{error}"),
            Self::Ongoing(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for WriteFailure {}

impl From<GitFailure> for WriteFailure {
    /// A Git that could not be run at all is reported as what it said.
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

impl From<SelectionError> for WriteFailure {
    /// The lines were what was refused, whatever Git said about them.
    fn from(error: SelectionError) -> Self {
        Self::Selection(error)
    }
}

impl From<PatchError> for WriteFailure {
    /// A patch's refusal is its own, whatever Git said about it.
    fn from(error: PatchError) -> Self {
        Self::Patch(error)
    }
}

impl From<ActionError> for WriteFailure {
    /// What Git said about a continue, skip or abort, as it said it.
    fn from(error: ActionError) -> Self {
        Self::Ongoing(error)
    }
}

/// What a write did, as the status bar tells it: the sentence the operation
/// reported and, when content was copied away first, where that copy is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteOutcome {
    /// The sentence the operation reports, shown as it is.
    pub message: String,
    /// The file or directory the discarded content was copied into.
    pub backup: Option<PathBuf>,
}

/// The one write entry point of the client, on the worktree at `root`. A
/// whole-file request is [`pitui_git::desktop::write`]; a request about lines
/// is [`pitui_git::desktop::select::apply`], which reads the patch again,
/// compares it with the fingerprint the view handed back and asks `git apply`
/// to check the patch before anything is applied; a discard or a restore is
/// [`pitui_git::desktop::discard`], which copies what it removes into `backup`
/// first. Every path was pre-checked and reaches Git as NUL-separated raw
/// bytes on stdin, never as a shell string, so no file name can act as a
/// pattern or an option.
pub async fn run_write(root: PathBuf, job: WriteJob) -> Result<WriteOutcome, WriteFailure> {
    match job {
        WriteJob::File(request) => {
            let report = pitui_git::desktop::write(&root, &request)?;
            Ok(WriteOutcome {
                message: report.message,
                backup: None,
            })
        }
        WriteJob::Lines { request, backup } => {
            let report = select::apply(&root, &request, backup.as_deref())?;
            Ok(WriteOutcome {
                message: report.message,
                backup: report.backup,
            })
        }
        WriteJob::Discard { request, backup } => {
            let report = discard::discard(&root, &request, backup.as_deref())?;
            Ok(WriteOutcome {
                message: report.message,
                backup: report.backup,
            })
        }
        WriteJob::Restore { request, backup } => {
            let report = discard::restore(&root, &request, backup.as_deref())?;
            Ok(WriteOutcome {
                message: report.message,
                backup: report.backup,
            })
        }
        WriteJob::Patch { patch, mode } => {
            let report = patch_io::import(&root, &patch, mode)?;
            Ok(WriteOutcome {
                message: report.message,
                backup: None,
            })
        }
        WriteJob::Ongoing(action) => {
            ongoing::execute(&root, action)?;
            let message = match ongoing::probe(&root) {
                Ok(Progress::Running(after)) => format!(
                    "{} Git stopped again: {}.",
                    action_done(action),
                    state_line(&after)
                ),
                _ => format!("{} Nothing is in progress any more.", action_done(action)),
            };
            Ok(WriteOutcome {
                message,
                backup: None,
            })
        }
    }
}

/// The first half of the sentence about a continue, skip or abort that went
/// through.
fn action_done(action: Action) -> &'static str {
    match action {
        Action::Continue => "Continued.",
        Action::Skip => "Skipped the step.",
        Action::Abort => "Aborted.",
        Action::End => "Ended the bisect.",
    }
}

/// Where an operation stands, for the sentence after a continue or skip: the
/// step of a rebase or a patch series, or what remains of a sequence.
fn state_line(after: &pitui_git::desktop::Ongoing) -> String {
    use pitui_git::desktop::Operation;
    let step = match &after.operation {
        Operation::Rebase(rebase) => rebase.step.map(|(n, total)| format!(" {n}/{total}")),
        Operation::Apply { step, .. } => step.map(|(n, total)| format!(" {n}/{total}")),
        Operation::CherryPick { remaining, .. } | Operation::Revert { remaining, .. } => {
            (*remaining > 0).then(|| format!(" with {remaining} more after this"))
        }
        _ => None,
    };
    let unresolved = after.conflicts.len();
    let mut line = format!(
        "The {}{} is still in progress",
        after.operation.noun(),
        step.unwrap_or_default()
    );
    if unresolved > 0 {
        line.push_str(&format!(
            " with {unresolved} unmerged path{}",
            if unresolved == 1 { "" } else { "s" }
        ));
    }
    line
}

/// Why a ref job did not happen: a ref Git would not move, a switch Git
/// refused, or a Git that failed. The sentence is [`Self::message`].
#[derive(Debug)]
pub enum RefFailure {
    Ref(RefError),
    Switch(SwitchError),
    /// A fast-forward Git could not make: a diverged upstream, one that is
    /// gone, or local changes in the way.
    FastForward(FastForwardError),
    /// A stash Git would not save to, apply or drop: an entry that is gone,
    /// options that disagree, or a patch too large to export.
    Stash(StashError),
    /// A merge, a rebase or a resolution Git would not make: a name that is no
    /// commit, a merge Git refused, a file that changed since the editor read
    /// it, or no merge tool configured.
    Merge(MergeError),
    /// A cherry-pick or a revert Git would not start or stopped finishing, or
    /// a reset Git refused: a commit that names none, a sequence Git refused,
    /// a backup ref Git could not make.
    Pick(PickError),
    Reset(ResetError),
    /// An interactive rebase Git would not plan or run: an unsupported
    /// topology, a todo Git refused, a backup ref Git could not make.
    Todo(TodoError),
    /// A bisect Git would not start or mark: a revision that names no commit,
    /// or Git's own refusal.
    Bisect(BisectError),
    Git(GitFailure),
}

impl RefFailure {
    /// The failure as the sentence a dialog or the banner shows: Git's own
    /// words without the command that heard them, in one line.
    pub fn message(&self) -> String {
        match self {
            Self::Ref(RefError::Git(failure))
            | Self::Pick(PickError::Git(failure))
            | Self::Reset(ResetError::Git(failure))
            | Self::Git(failure) => failure.stderr.clone(),
            Self::Stash(StashError::Git(failure)) => failure.stderr.clone(),
            Self::Merge(MergeError::Git(failure)) => failure.stderr.clone(),
            Self::Merge(MergeError::Refused { stderr, .. }) => stderr.clone(),
            Self::Pick(PickError::Refused { stderr, .. })
            | Self::Reset(ResetError::Refused { stderr, .. })
            | Self::Todo(TodoError::Refused { stderr, .. })
            | Self::Bisect(BisectError::Refused { stderr, .. }) => stderr.clone(),
            Self::Todo(TodoError::Git(failure)) | Self::Bisect(BisectError::Git(failure)) => {
                failure.stderr.clone()
            }
            Self::Merge(error) => error.to_string(),
            Self::Pick(error) => error.to_string(),
            Self::Reset(error) => error.to_string(),
            Self::Todo(error) => error.to_string(),
            Self::Bisect(error) => error.to_string(),
            Self::Stash(error) => error.to_string(),
            Self::Ref(error) => error.to_string(),
            Self::FastForward(FastForwardError::Git(failure)) => failure.stderr.clone(),
            Self::FastForward(error) => error.to_string(),
            Self::Switch(SwitchError::Ref(RefError::Git(failure))) => failure.stderr.clone(),
            Self::Switch(SwitchError::LocalChanges(line)) => {
                line.trim_start_matches("error:").trim().to_string()
            }
            Self::Switch(SwitchError::Git { failure, restored }) => {
                let mut text = failure.stderr.clone();
                if *restored {
                    text.push_str("; the stash was put back");
                }
                text
            }
            Self::Switch(error) => error.to_string(),
        }
    }
}

impl fmt::Display for RefFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ref(error) => write!(formatter, "{error}"),
            Self::Switch(error) => write!(formatter, "{error}"),
            Self::FastForward(error) => write!(formatter, "{error}"),
            Self::Stash(error) => write!(formatter, "{error}"),
            Self::Merge(error) => write!(formatter, "{error}"),
            Self::Pick(error) => write!(formatter, "{error}"),
            Self::Reset(error) => write!(formatter, "{error}"),
            Self::Todo(error) => write!(formatter, "{error}"),
            Self::Bisect(error) => write!(formatter, "{error}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl From<FastForwardError> for RefFailure {
    fn from(error: FastForwardError) -> Self {
        Self::FastForward(error)
    }
}

impl std::error::Error for RefFailure {}

impl From<RefError> for RefFailure {
    fn from(error: RefError) -> Self {
        Self::Ref(error)
    }
}

impl From<SwitchError> for RefFailure {
    fn from(error: SwitchError) -> Self {
        Self::Switch(error)
    }
}

impl From<GitFailure> for RefFailure {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

impl From<StashError> for RefFailure {
    fn from(error: StashError) -> Self {
        Self::Stash(error)
    }
}

impl From<MergeError> for RefFailure {
    fn from(error: MergeError) -> Self {
        Self::Merge(error)
    }
}

impl From<PickError> for RefFailure {
    fn from(error: PickError) -> Self {
        Self::Pick(error)
    }
}

impl From<ResetError> for RefFailure {
    fn from(error: ResetError) -> Self {
        Self::Reset(error)
    }
}

impl From<TodoError> for RefFailure {
    fn from(error: TodoError) -> Self {
        Self::Todo(error)
    }
}

impl From<BisectError> for RefFailure {
    fn from(error: BisectError) -> Self {
        Self::Bisect(error)
    }
}

/// A new directory for the helper scripts of one interactive rebase: Git's
/// sequence editor and message editor live here for as long as the rebase
/// runs, and nothing else does.
fn helper_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |passed| passed.as_nanos());
    std::env::temp_dir().join(format!("pitui-rebase-{}-{nanos}", std::process::id()))
}

/// The one ref entry point of the client, on the worktree at `root`; every
/// job is [`pitui_git::desktop::ref_ops`], which checks each name with Git
/// before anything moves. The sentences are what the status bar says.
pub async fn run_ref(root: PathBuf, job: RefJob) -> Result<RefOutcome, RefFailure> {
    match &job {
        RefJob::Switch { target, changes } => {
            let report = ref_ops::switch(&root, target, *changes)?;
            Ok(RefOutcome {
                message: match &report.branch {
                    Some(branch) => format!("Switched to branch {branch}."),
                    None => format!(
                        "Switched to commit {} (detached HEAD).",
                        report.head.short()
                    ),
                },
                warning: match &report.restore {
                    Restore::Conflict(problem) => Some(format!(
                        "The stash was not put back: {problem} The entry is kept in the stash list."
                    )),
                    _ => None,
                },
                deleted: None,
            })
        }
        RefJob::CreateBranch { name, start, track } => {
            ref_ops::create_branch(&root, name, start, *track)?;
            Ok(RefOutcome::done(format!(
                "Created branch {name} from {}.",
                start_label(start)
            )))
        }
        RefJob::RenameBranch { old, new } => {
            ref_ops::rename_branch(&root, old, new)?;
            Ok(RefOutcome::done(format!("Renamed {old} to {new}.")))
        }
        RefJob::DeleteBranches { names, which } => {
            let deleted = ref_ops::delete_branches(&root, names, *which, false)?;
            Ok(RefOutcome::deletions(deleted, "branch"))
        }
        RefJob::SetUpstream { branch, upstream } => {
            ref_ops::set_upstream(&root, branch, upstream)?;
            Ok(RefOutcome::done(format!("{branch} now tracks {upstream}.")))
        }
        RefJob::UnsetUpstream { branch } => {
            ref_ops::unset_upstream(&root, branch)?;
            Ok(RefOutcome::done(format!(
                "{branch} no longer tracks a remote branch."
            )))
        }
        RefJob::CreateTag {
            name,
            target,
            message,
        } => {
            ref_ops::create_tag(&root, name, target, message.as_deref())?;
            Ok(RefOutcome::done(format!(
                "Created {} tag {name} at {}.",
                if message.is_some() {
                    "annotated"
                } else {
                    "lightweight"
                },
                target.short()
            )))
        }
        RefJob::DeleteTags { names } => {
            let deleted = ref_ops::delete_tags(&root, names)?;
            Ok(RefOutcome::deletions(deleted, "tag"))
        }
        RefJob::FastForward { branch } => {
            let report = sync_ops::fast_forward(&root, branch)?;
            Ok(RefOutcome::done(match report.outcome() {
                sync_ops::FastForwardOutcome::FastForwarded => format!(
                    "Fast-forwarded {} to {} ({} \u{2192} {}).",
                    report.branch,
                    report.upstream,
                    report.from.short(),
                    report.to.short()
                ),
                sync_ops::FastForwardOutcome::AlreadyUpToDate => {
                    format!(
                        "{} is already up to date with {}.",
                        report.branch, report.upstream
                    )
                }
            }))
        }
        RefJob::StashSave {
            message,
            untracked,
            keep_index,
            staged_only,
            paths,
        } => {
            let options = StashOptions {
                message: message.clone(),
                untracked: *untracked,
                keep_index: *keep_index,
                staged_only: *staged_only,
            };
            Ok(match stash_ops::save(&root, paths.as_deref(), &options)? {
                SaveOutcome::Saved(stash) => {
                    RefOutcome::done(format!("Saved {}.", stash_line(&stash)))
                }
                SaveOutcome::NothingToSave => {
                    RefOutcome::done("Nothing to stash: no changes match.".to_string())
                }
            })
        }
        RefJob::StashApply { oid } => {
            let label = stash_label(&root, oid)?;
            let outcome = stash_ops::apply(&root, oid, true)?;
            Ok(applied(&label, outcome, false))
        }
        RefJob::StashPop { oid } => {
            let label = stash_label(&root, oid)?;
            let report = stash_ops::pop(&root, oid, true)?;
            Ok(applied(&label, report.outcome, report.dropped))
        }
        RefJob::StashDrop { oids } => {
            let labels = stash_labels(&root, oids);
            let deleted: Vec<Deletion> = stash_ops::drop(&root, oids)?
                .into_iter()
                .zip(labels)
                .map(|(deletion, label)| Deletion {
                    name: label,
                    result: match deletion {
                        StashDeletion::Dropped => Ok(()),
                        StashDeletion::Missing => Err("no longer in the stash list".to_string()),
                        StashDeletion::Failed(reason) => Err(reason),
                    },
                })
                .collect();
            let gone: Vec<&str> = deleted
                .iter()
                .filter(|deletion| deletion.result.is_ok())
                .map(|deletion| deletion.name.as_str())
                .collect();
            let kept: Vec<String> = deleted
                .iter()
                .filter_map(|deletion| {
                    deletion
                        .result
                        .as_ref()
                        .err()
                        .map(|reason| format!("{}: {reason}", deletion.name))
                })
                .collect();
            Ok(RefOutcome {
                message: match gone.len() {
                    0 => "Nothing to delete.".to_string(),
                    1 => format!("Deleted {}.", gone[0]),
                    count => format!("Deleted {count} stash{}.", plural(count)),
                },
                warning: (!kept.is_empty())
                    .then(|| format!("Not deleted \u{2014} {}.", kept.join(" "))),
                deleted: Some(deleted),
            })
        }
        RefJob::StashRename { oid, message } => {
            let stash = stash_ops::rename(&root, oid, message)?;
            Ok(RefOutcome::done(format!(
                "Renamed the stash to \u{201c}{message}\u{201d}; it is now {}.",
                stash.selector
            )))
        }
        RefJob::Merge {
            request,
            source,
            branch,
        } => {
            let report = merge_ops::merge(&root, request)?;
            Ok(merge_outcome(&report, source, branch))
        }
        RefJob::Rebase {
            request,
            onto,
            branch,
        } => {
            let report = merge_ops::rebase(&root, request)?;
            Ok(rebase_outcome(&report, branch, onto))
        }
        RefJob::CherryPick { request, branch } => {
            let report = pick_ops::cherry_pick(&root, request)?;
            Ok(pick_outcome(
                &report,
                PickKind::CherryPick,
                branch.as_deref(),
            ))
        }
        RefJob::Revert { request, branch } => {
            let report = pick_ops::revert(&root, request)?;
            Ok(pick_outcome(&report, PickKind::Revert, branch.as_deref()))
        }
        RefJob::Reset {
            target,
            mode,
            backup,
            branch,
        } => {
            // Counted before anything moves: what a hard reset discards is
            // gone once it ran, and the notice says how much that was.
            let discarded = reset_ops::reset_scope(&root)
                .map(|scope| scope.staged + scope.unstaged)
                .unwrap_or(0);
            let report = reset_ops::reset(&root, target, *mode, backup.as_deref())?;
            Ok(reset_outcome(&report, branch.as_deref(), discarded))
        }
        RefJob::RebaseTodo { rebase, branch } => {
            // The helper scripts are written under a directory of their own,
            // gone once Git's editors have run; nothing of the todo goes
            // through a shell string.
            let helpers = helper_dir();
            std::fs::create_dir_all(&helpers).map_err(|error| {
                RefFailure::Todo(TodoError::Options(format!(
                    "The rebase helpers could not be written under {}: {error}",
                    helpers.display()
                )))
            })?;
            let report = todo_ops::run(&root, rebase, &helpers)?;
            let _ = std::fs::remove_dir_all(&helpers);
            // The result is compared with what the plan said it should be;
            // a comparison Git could not make is said, not hidden.
            let checked = match &report.outcome {
                todo_ops::RebaseOutcome::Finished { .. } => Some(
                    todo_ops::check(
                        &root,
                        &rebase.plan,
                        &rebase.steps,
                        &rebase.messages,
                        &report.to,
                    )
                    .map_err(|error| error.to_string()),
                ),
                todo_ops::RebaseOutcome::Stopped { .. } => None,
            };
            let compared = checked.as_ref().map(|result| match result {
                Ok(check) => Ok(check),
                Err(sentence) => Err(sentence.as_str()),
            });
            Ok(todo_outcome(&report, branch.as_deref(), compared))
        }
        RefJob::BisectStart { bad, good } => {
            let mark = bisect_ops::start(
                &root,
                &bisect_ops::BisectStart {
                    bad: bad.clone(),
                    good: good.clone(),
                },
            )?;
            Ok(bisect_outcome(&mark))
        }
        RefJob::BisectMark { mark, oids } => {
            let report = bisect_ops::mark(&root, *mark, oids)?;
            Ok(bisect_outcome(&report))
        }
        RefJob::TakeSide { paths, side } => {
            let report = merge_ops::take_side(&root, paths, *side)?;
            Ok(taken_side(&report, *side))
        }
        RefJob::SaveResolution {
            path,
            bytes,
            expected,
        } => {
            let resolution = merge_ops::save_resolution(&root, path, bytes, expected)?;
            Ok(RefOutcome::done(if resolution.remaining == 0 {
                format!(
                    "Resolved {path}; every conflict is settled. Continue the operation from its \
                     strip when the rest of the result is reviewed."
                )
            } else {
                format!(
                    "Resolved {path}; {} conflict{} remain{}.",
                    resolution.remaining,
                    plural(resolution.remaining),
                    if resolution.remaining == 1 { "s" } else { "" }
                )
            }))
        }
        RefJob::Mergetool { path, gui } => {
            let report = merge_ops::run_mergetool(&root, path, *gui)?;
            let mut message = format!("Ran {} on {path}.", report.tool);
            if report.staged_by_git {
                message.push_str(" Git staged the file as resolved.");
            }
            if !report.said.is_empty() {
                message.push(' ');
                message.push_str(&report.said);
            }
            Ok(RefOutcome {
                message,
                warning: (!report.staged_by_git).then(|| {
                    if report.markers_left {
                        "The file still holds conflict markers; it is not staged. Resolve it \
                         here or in the tool again."
                            .to_string()
                    } else {
                        "The tool did not say the file is resolved, so it is not staged. \
                         Review the diff and resolve it here."
                            .to_string()
                    }
                }),
                deleted: None,
            })
        }
    }
}

/// What taking one side did, as the notice and the banner say it: which files
/// got that side's version, which it deleted, and which stayed unresolved with
/// Git's or the client's reason.
fn taken_side(report: &merge_ops::SideReport, side: Side) -> RefOutcome {
    let mut done: Vec<String> = Vec::new();
    if !report.updated.is_empty() {
        done.push(format!(
            "took {} for {}",
            side.name(),
            paths_text(&report.updated)
        ));
    }
    if !report.deleted.is_empty() {
        done.push(format!("deleted {}", paths_text(&report.deleted)));
    }
    let message = if done.is_empty() {
        format!("Nothing was resolved with {}.", side.name())
    } else {
        let mut text = done.join("; ");
        text[..1].make_ascii_uppercase();
        format!("{text}.")
    };
    let kept: Vec<String> = report
        .failed
        .iter()
        .map(|(path, reason)| format!("{path}: {}", first_sentence(reason)))
        .collect();
    RefOutcome {
        message,
        warning: (!kept.is_empty()).then(|| format!("Not resolved \u{2014} {}.", kept.join(" "))),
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

/// Asks Git what the merge would do without changing anything; see
/// [`pitui_git::desktop::merge_ops::preview_merge`]. The sentence of a failure
/// is what the dialog shows in place of the prediction.
pub async fn merge_preview(root: PathBuf, request: MergeRequest) -> Result<MergePreview, String> {
    merge_ops::preview_merge(&root, &request).map_err(|error| error.to_string())
}

/// Asks Git what the cherry-pick or the revert would do, commit by commit,
/// each tried on its own; see [`pitui_git::desktop::pick_ops`]. The sentence of
/// a failure is what the dialog shows in place of the prediction.
pub async fn pick_preview(
    root: PathBuf,
    request: Result<PickRequest, RevertRequest>,
) -> Result<PickPreview, String> {
    match &request {
        Ok(request) => pick_ops::preview_pick(&root, request),
        Err(request) => pick_ops::preview_revert(&root, request),
    }
    .map_err(|error| error.to_string())
}

/// Counts what a reset of the worktree would touch, changing nothing; see
/// [`pitui_git::desktop::reset_ops::reset_scope`]. The sentence of a failure is
/// what the dialog shows in place of the counts.
pub async fn reset_scope(root: PathBuf) -> Result<ResetScope, String> {
    reset_ops::reset_scope(&root).map_err(|error| error.to_string())
}

/// Reads where `HEAD` has been, newest first, each entry with whether its
/// object is still there and whether any ref reaches it; see
/// [`pitui_git::desktop::reflog_ops::reflog`]. The sentence of a failure is
/// what the reflog list shows in place of the entries.
pub async fn reflog(root: PathBuf, limit: usize) -> Result<Vec<ReflogEntry>, String> {
    reflog_ops::reflog(&root, limit).map_err(|failure| failure.to_string())
}

/// Asks Git what the rebase would do, commit by commit; see
/// [`pitui_git::desktop::merge_ops::preview_rebase`].
pub async fn rebase_preview(
    root: PathBuf,
    request: RebaseRequest,
) -> Result<RebasePreview, String> {
    merge_ops::preview_rebase(&root, &request).map_err(|error| error.to_string())
}

/// Asks Git which commits an interactive rebase of `request` would replay,
/// in order, and whether it can; see
/// [`pitui_git::desktop::todo_ops::plan`]. The sentence of a failure is what
/// the dialog shows in place of the list.
pub async fn todo_plan(root: PathBuf, request: PlanRequest) -> Result<TodoPlan, String> {
    todo_ops::plan(&root, &request).map_err(|error| error.to_string())
}

/// What taking `side` for `paths` would do, deleting included; see
/// [`pitui_git::desktop::merge_ops::side_effects`].
pub async fn side_effects(
    root: PathBuf,
    paths: Vec<GitPath>,
    side: Side,
) -> Result<SideEffects, String> {
    merge_ops::side_effects(&root, &paths, side).map_err(|error| error.to_string())
}

/// Which merge tool the repository configures, if any; see
/// [`pitui_git::desktop::merge_ops::mergetool_config`]. The error stays typed,
/// since the assistant shows "none configured" apart from a failure to read.
pub async fn mergetool_config(root: PathBuf) -> Result<MergetoolConfig, MergeError> {
    merge_ops::mergetool_config(&root)
}

/// The most the merge editor reads of one version; a file past it is reported
/// by its size and settled by side or in an external tool.
pub const MERGE_EDITOR_LIMIT: usize = 1024 * 1024;

/// What the merge editor needs to show one conflicted file: the file as Git
/// wrote it into the working tree, and the three versions the index holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergeFileRead {
    pub result: FileRead,
    pub ours: FileRead,
    pub theirs: FileRead,
    pub base: FileRead,
}

/// Reads the conflicted file and its versions; see
/// [`pitui_git::desktop::merge_ops::read_conflict_file`] and
/// [`pitui_git::desktop::merge_ops::read_version`]. A side with no version, or
/// a submodule, reads as missing.
pub async fn read_merge_file(root: PathBuf, conflict: Conflict) -> Result<MergeFileRead, String> {
    let limit = MERGE_EDITOR_LIMIT;
    let sentence = |error: MergeError| RefFailure::Merge(error).message();
    let read = |version: Option<&pitui_git::desktop::Version>| {
        version
            .map(|version| merge_ops::read_version(&root, version, limit))
            .unwrap_or(Ok(FileRead::Missing))
            .map_err(sentence)
    };
    let result = merge_ops::read_conflict_file(&root, &conflict.path, limit).map_err(sentence)?;
    Ok(MergeFileRead {
        result,
        ours: read(conflict.ours.as_ref())?,
        theirs: read(conflict.theirs.as_ref())?,
        base: read(conflict.base.as_ref())?,
    })
}

/// `stash@{2}: On main: the message` — how the notice names a saved entry.
fn stash_line(stash: &Stash) -> String {
    format!("{}: {}", stash.selector, stash.subject)
}

/// The selector an entry has now, read from the list rather than remembered,
/// for the sentence that says what applying it did.
fn stash_label(root: &Path, oid: &CommitHash) -> Result<String, StashError> {
    Ok(stash_ops::list(root)?
        .into_iter()
        .find(|stash| &stash.oid == oid)
        .map(|stash| stash.selector)
        .unwrap_or_else(|| format!("stash {}", oid.short())))
}

/// A name for every entry of `oids` in their order: the selector the list
/// gives it now, or the commit id of one the list no longer holds.
fn stash_labels(root: &Path, oids: &[CommitHash]) -> Vec<String> {
    let listed = stash_ops::list(root).unwrap_or_default();
    oids.iter()
        .map(|oid| {
            listed
                .iter()
                .find(|stash| &stash.oid == oid)
                .map(|stash| stash.selector.clone())
                .unwrap_or_else(|| format!("stash {}", oid.short()))
        })
        .collect()
}

/// The outcome of putting an entry back, as the notice and the banner say it:
/// a clean apply, one that dropped the entry, or a conflict that kept it.
fn applied(label: &str, outcome: ApplyOutcome, dropped: bool) -> RefOutcome {
    let what = if dropped { "Popped" } else { "Applied" };
    match outcome {
        ApplyOutcome::Applied => RefOutcome::done(format!("{what} {label}.")),
        ApplyOutcome::Conflict { paths } => RefOutcome {
            message: format!("{what} {label} with conflicts; the stash was kept."),
            warning: Some(format!(
                "Conflicts in {} file{}: {}",
                paths.len(),
                plural(paths.len()),
                paths
                    .iter()
                    .map(|path| path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            deleted: None,
        },
        ApplyOutcome::WouldOverwrite { paths } => RefOutcome {
            message: format!("{label} was not applied; the stash was kept."),
            warning: Some(format!(
                "Local changes would be overwritten: {}",
                paths
                    .iter()
                    .map(|path| path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            deleted: None,
        },
    }
}

/// What the tag `name` says about itself; see
/// [`pitui_git::desktop::ref_ops::tag_details`].
pub async fn tag_details(root: PathBuf, name: String) -> Result<TagDetails, RefError> {
    ref_ops::tag_details(&root, &name)
}

/// Writes the patch `request` names, as Git writes it from the repository at
/// `root`: a file between two ends, the chosen lines of that file, the whole
/// working tree, one commit or a range of commits. Nothing is taken from the
/// viewer, so the patch is never a truncated or re-flowed one; see
/// [`pitui_git::desktop::patch_io`].
pub async fn export(root: PathBuf, request: ExportRequest) -> Result<Exported, PatchError> {
    match &request {
        ExportRequest::File { target, options } => patch_io::export_file(
            &root,
            &target.base,
            &target.target,
            &target.entry.path,
            options,
        ),
        ExportRequest::Selection {
            target,
            options,
            selection,
            fingerprint,
        } => patch_io::export_selection(
            &root,
            &ChosenLines {
                base: target.base.clone(),
                target: target.target.clone(),
                path: target.entry.path.clone(),
                options: *options,
                selection: selection.clone(),
                fingerprint: *fingerprint,
            },
        ),
        ExportRequest::WorkingTree => patch_io::export_worktree(&root),
        ExportRequest::Commit { oid, .. } => {
            patch_io::export_commits(&root, &CommitRange::One(oid.clone()))
        }
        ExportRequest::Range { base, tip } => patch_io::export_commits(
            &root,
            &CommitRange::Since {
                base: base.clone(),
                tip: tip.clone(),
            },
        ),
        ExportRequest::Stash { stash, untracked } => {
            patch_io::export_stash(&root, stash, *untracked)
        }
    }
}

/// Asks Git what the `patch` would do to the worktree at `root` — which paths,
/// which lines, whether it applies, and whether it would go through `git am`
/// — before anything is written; see [`pitui_git::desktop::patch_io::inspect`].
pub async fn preview(root: PathBuf, patch: Vec<u8>) -> Result<PatchPreview, PatchError> {
    patch_io::inspect(&root, &patch)
}

/// What [`load_with_context`] brought back: the snapshot, the commit context
/// of the worktree it named, and what Git has in progress there. `context` is
/// `None` when the snapshot failed — there is no repository to ask then — and
/// `Err` when the repository is there but cannot say what a commit would
/// contain. `progress` is what the state files under the git-dir say, and
/// `conflicts` the unmerged paths as the index stages classify them — of the
/// operation when one is in progress, else of the working tree, so a
/// conflicted `git stash pop` is listed although nothing can be continued.
pub struct Loaded {
    pub snapshot: Result<Snapshot, GitFailure>,
    pub context: Option<Result<CommitContext, GitFailure>>,
    pub progress: Progress,
    pub conflicts: Vec<Conflict>,
    /// The stash entries of the worktree, as the sidebar lists them; `Err`
    /// when the snapshot failed or Git could not list them.
    pub stashes: Result<Vec<Stash>, StashError>,
    /// The bisect in progress and the regions its terms draw over the
    /// history; `None` and empty when none is.
    pub bisect: Option<BisectState>,
    pub bisect_regions: BisectRegions,
}

/// [`load`] followed by the commit context of the worktree the snapshot named
/// and by what Git has in progress there, so one refresh brings the working
/// tree, everything the commit editor shows — the commit an amend would
/// replace, what the index holds, whether Git knows who is committing — and
/// the operation strip. Both are asked for only once the snapshot landed, and
/// from the root it reported rather than from the directory the request named,
/// so a repository reached through a symlink is asked once.
pub async fn load_with_context(request: LoadRequest) -> Loaded {
    let snapshot = load(request).await;
    let (context, progress, conflicts, stashes, bisect, bisect_regions) = match &snapshot {
        Ok(snapshot) => {
            let root = &snapshot.root;
            let stashes = stash_ops::list(root);
            let progress = ongoing::probe(root).unwrap_or(Progress::None);
            // Read only while a bisect runs: Git's state files are asked for
            // the terms, and the history for the commits between them.
            let bisect = match &progress {
                Progress::Running(ongoing)
                    if matches!(ongoing.operation, ongoing::Operation::Bisect { .. }) =>
                {
                    bisect_ops::state(root).ok().filter(|state| state.running)
                }
                _ => None,
            };
            let bisect_regions = match &bisect {
                Some(_) => bisect_ops::regions(root).unwrap_or_default(),
                None => BisectRegions::default(),
            };
            let conflicts = match &progress {
                Progress::Running(ongoing) => ongoing.conflicts.clone(),
                _ if snapshot.changes.iter().any(|change| change.is_conflicted()) => {
                    ongoing::conflicts(root).unwrap_or_default()
                }
                _ => Vec::new(),
            };
            (
                Some(commit_context(root.clone()).await),
                progress,
                conflicts,
                stashes,
                bisect,
                bisect_regions,
            )
        }
        Err(_) => (
            None,
            Progress::None,
            Vec::new(),
            Err(no_repository()),
            None,
            BisectRegions::default(),
        ),
    };
    Loaded {
        snapshot,
        context,
        progress,
        conflicts,
        stashes,
        bisect,
        bisect_regions,
    }
}

/// The failure of a stash listing asked of a directory that is no repository;
/// the snapshot's own failure is the one shown.
fn no_repository() -> StashError {
    StashError::Options("no repository to list the stashes of".to_string())
}

/// Everything the commit editor shows or refuses on, read from the worktree at
/// `root`; see [`pitui_git::desktop::commit_context`].
pub async fn commit_context(root: PathBuf) -> Result<CommitContext, GitFailure> {
    pitui_git::desktop::commit_context(&root)
}

/// Commits the index of the worktree at `root` with the message of `request`;
/// see [`pitui_git::desktop::commit`]. The message goes to Git's stdin and the
/// repository's hooks run, so what Git refused comes back with the message a
/// hook rewrote, and the draft is never lost here.
pub async fn commit(root: PathBuf, request: CommitRequest) -> Result<CommitReport, CommitError> {
    pitui_git::desktop::commit(&root, &request)
}

/// Everything the repository manager shows about the repository at `root`;
/// see [`pitui_git::desktop::summary`].
pub async fn summary(root: PathBuf) -> Result<RepoSummary, GitFailure> {
    pitui_git::desktop::summary(&root)
}

/// Creates a repository in `path`, the one write of the repository manager;
/// see [`pitui_git::desktop::init`].
pub async fn init(path: PathBuf, options: InitOptions) -> Result<InitReport, InitError> {
    pitui_git::desktop::init(&path, &options)
}

/// Looks for repositories under `root`; see [`pitui_git::desktop::scan`].
pub async fn scan(root: PathBuf, limits: ScanLimits) -> Result<ScanOutcome, ScanError> {
    pitui_git::desktop::scan(&root, &limits)
}

/// Loads the next page of the history chain on screen; see
/// [`pitui_git::desktop::history`].
pub async fn load_page(root: PathBuf, request: PageRequest) -> Result<HistoryPage, GitFailure> {
    pitui_git::desktop::history(
        &root,
        &request.tips,
        request.first_parent,
        request.skip,
        request.limit,
    )
}

pub async fn load_details(
    root: PathBuf,
    oid: CommitHash,
    parent: usize,
) -> Result<Details, GitFailure> {
    pitui_git::desktop::details(&root, &oid, parent)
}

/// Lists the files that differ between two ends; see
/// [`pitui_git::desktop::compare`].
pub async fn compare(
    root: PathBuf,
    base: DiffEnd,
    target: DiffEnd,
) -> Result<Comparison, GitFailure> {
    pitui_git::desktop::compare(&root, &base, &target)
}

/// The patch of one file between two ends, cut at [`MAX_PATCH_BYTES`]. An
/// untracked file is the one case Git's diff prints nothing for, so its
/// content is read from the working tree instead.
pub async fn patch(root: PathBuf, request: PatchRequest) -> Result<PatchText, GitFailure> {
    let target = request.target;
    let path = &target.entry.path;
    if matches!(
        (&target.base, &target.target),
        (DiffEnd::EmptyTree, DiffEnd::Worktree)
    ) {
        return patches::untracked_patch(&root, path, MAX_PATCH_BYTES);
    }
    let options = PatchOptions {
        context: request.context,
        ignore_space: request.ignore_space,
    };
    patches::patch(&root, &target.base, &target.target, path, &options)
}

/// The bytes of one file on one end of a comparison, cut at `limit` bytes:
/// what the image view decodes when a patch says nothing about the file. An
/// end without the file is [`BlobRead::Missing`] and a file past the limit is
/// reported by its size; see [`pitui_git::desktop::blob::read`].
pub async fn blob(
    root: PathBuf,
    end: DiffEnd,
    path: GitPath,
    limit: usize,
) -> Result<BlobRead, GitFailure> {
    blob::read(&root, &end, &path, limit)
}

/// The commits of the worktree at `root` that match `query`; see
/// [`pitui_git::desktop::search::search`]. Every field of the query is text
/// the user typed and nothing else: the search crate treats none of it as a
/// revision, a range, an option or a pathspec, and refuses what it cannot
/// pass to Git before anything runs.
pub async fn search(root: PathBuf, query: SearchQuery) -> Result<SearchOutcome, SearchError> {
    pitui_git::desktop::search::search(&root, &query)
}

/// The commits that changed one file — followed through its renames — or
/// anything under one directory; see [`pitui_git::desktop::file_history`].
/// The process is killed when `cancel` is set.
pub async fn file_history(
    root: PathBuf,
    request: HistoryRequest,
    cancel: Arc<AtomicBool>,
) -> Result<FileHistory, HistoryError> {
    history_ops::file_history(&root, &request, &cancel)
}

/// The commits that changed a range of lines of one file; see
/// [`pitui_git::desktop::line_history`]. The process is killed when `cancel`
/// is set.
pub async fn line_history(
    root: PathBuf,
    request: LineHistoryRequest,
    cancel: Arc<AtomicBool>,
) -> Result<LineHistory, LineHistoryError> {
    history_ops::line_history(&root, &request, &cancel)
}

/// Who wrote every line of one file; see [`pitui_git::desktop::blame`]. The
/// process is killed when `cancel` is set.
pub async fn blame(
    root: PathBuf,
    request: GitBlameRequest,
    cancel: Arc<AtomicBool>,
) -> Result<Blame, BlameError> {
    blame_ops::blame(&root, &request, &cancel)
}

/// The first parent of a commit, `None` for a root commit; see
/// [`pitui_git::desktop::parent`].
pub async fn blame_parent(
    root: PathBuf,
    oid: CommitHash,
) -> Result<Option<CommitHash>, GitFailure> {
    blame_ops::parent(&root, &oid)
}

/// The statistics of the history; see [`pitui_git::desktop::stats`]. The
/// process is killed when `cancel` is set.
pub async fn stats(
    root: PathBuf,
    request: GitStatsRequest,
    cancel: Arc<AtomicBool>,
) -> Result<Stats, StatsError> {
    stats_ops::stats(&root, &request, &cancel)
}

use std::sync::Arc;
/// The network jobs, which talk to a remote and so can hang: a cancel flag
/// kills the process, a `Sender` carries the progress lines while Git runs,
/// and the remote operations are the configuration of this repository.
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;

use pitui_git::desktop::remote_ops::{
    self as remote_ops, CloneError, CloneReport, FetchError, FetchEvent, FetchReport, Remote,
    RemoteError, TestError, TestReport,
};

/// How long a connection test may take before its process is killed.
pub const TEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The remotes of the repository at `root`; see
/// [`pitui_git::desktop::remote_ops::remotes`].
pub async fn remotes(root: PathBuf) -> Result<Vec<Remote>, RemoteError> {
    remote_ops::remotes(&root)
}

/// The refs of the repository at `root` as the sidebar lists them, with the
/// upstream state of every local branch: what the push dialog lists.
pub async fn refs(root: PathBuf) -> Result<Refs, GitFailure> {
    pitui_git::desktop::refs(&root)
}

/// The validation of a remote name the dialog runs as the user types.
pub fn check_remote_name(name: &str) -> Result<(), RemoteError> {
    remote_ops::check_remote_name(name)
}

/// The validation of a URL the dialogs run as the user types.
pub fn check_url(url: &str) -> Result<(), RemoteError> {
    remote_ops::check_url(url)
}

/// The name a clone of `url` gets unless the user types one.
pub fn clone_name(url: &str) -> Option<String> {
    remote_ops::default_clone_name(url)
}

/// The HTTPS form of an SSH URL and back, where both exist.
pub fn toggle_url(url: &str) -> Option<String> {
    remote_ops::toggle_url(url)
}

pub async fn add_remote(root: PathBuf, name: String, url: String) -> Result<Remote, RemoteError> {
    remote_ops::add_remote(&root, &name, &url)
}

pub async fn remove_remote(root: PathBuf, name: String) -> Result<(), RemoteError> {
    remote_ops::remove_remote(&root, &name)
}

pub async fn rename_remote(root: PathBuf, old: String, new: String) -> Result<(), RemoteError> {
    remote_ops::rename_remote(&root, &old, &new)
}

pub async fn set_remote_url(
    root: PathBuf,
    name: String,
    url: String,
    push: bool,
) -> Result<(), RemoteError> {
    remote_ops::set_remote_url(&root, &name, &url, push)
}

/// Asks `url` for its refs with `ls-remote`, from `cwd`; the process is killed
/// at [`TEST_TIMEOUT`] or when `cancel` is set.
pub async fn test_url(
    cwd: PathBuf,
    url: String,
    cancel: Arc<AtomicBool>,
) -> Result<TestReport, TestError> {
    remote_ops::test_url(&cwd, &url, TEST_TIMEOUT, &cancel)
}

/// Fetches `remote`, or every remote when `None`, pruning stale tracking refs
/// when asked; every progress line goes to `events` while Git runs, and the
/// process is killed when `cancel` is set.
pub async fn fetch(
    root: PathBuf,
    remote: Option<String>,
    prune: bool,
    cancel: Arc<AtomicBool>,
    events: Sender<FetchEvent>,
) -> Result<FetchReport, FetchError> {
    remote_ops::fetch(
        &root,
        remote.as_deref(),
        prune,
        &cancel,
        None,
        &mut |event| {
            // A receiver that went away only means nobody shows the progress
            // any more; the fetch itself runs to the end or to its cancel.
            let _ = events.send(event);
        },
    )
}

/// Clones `url` into `target`, from `cwd`; the progress goes to `events`, and
/// the process is killed when `cancel` is set.
pub async fn clone(
    cwd: PathBuf,
    url: String,
    target: PathBuf,
    cancel: Arc<AtomicBool>,
    events: Sender<FetchEvent>,
) -> Result<CloneReport, CloneError> {
    remote_ops::clone(&cwd, &url, &target, &cancel, None, &mut |event| {
        let _ = events.send(event);
    })
}

use pitui_git::desktop::sync_ops::{
    self as sync_ops, FastForwardError, PullError, PullOptions, PullReport, PushError, PushOptions,
    PushReport, PushTarget, SyncEvent,
};

/// Asks Git what pushing `targets` to `remote` would do, without doing it;
/// see [`pitui_git::desktop::sync_ops::push_plan`]. A dry run talks to the
/// remote, so it is killed at [`TEST_TIMEOUT`].
pub async fn push_plan(
    root: PathBuf,
    remote: String,
    targets: Vec<PushTarget>,
    options: PushOptions,
    cancel: Arc<AtomicBool>,
) -> Result<PushReport, PushError> {
    sync_ops::push_plan(
        &root,
        &remote,
        &targets,
        &options,
        &cancel,
        Some(PLAN_TIMEOUT),
    )
}

/// How long a dry run may take: it talks to the remote, but the user is
/// waiting on the dialog.
pub const PLAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Pushes `targets` to `remote` with `options`; every progress line goes to
/// `events` while Git runs, and the process is killed when `cancel` is set.
/// The options carry the leases of a protected push, each naming the commit
/// the remote has to be at — never a forced push without one.
pub async fn push(
    root: PathBuf,
    remote: String,
    targets: Vec<PushTarget>,
    options: PushOptions,
    cancel: Arc<AtomicBool>,
    events: Sender<FetchEvent>,
) -> Result<PushReport, PushError> {
    sync_ops::push(
        &root,
        &remote,
        &targets,
        &options,
        &cancel,
        None,
        &mut |event| {
            // A receiver that went away only means nobody shows the progress
            // any more; the push itself runs to the end or to its cancel.
            let _ = events.send(sync_event(event));
        },
    )
}

/// Pulls the upstream of the current branch with `options`; the progress goes
/// to `events`, and the process is killed when `cancel` is set.
pub async fn pull(
    root: PathBuf,
    options: PullOptions,
    cancel: Arc<AtomicBool>,
    events: Sender<FetchEvent>,
) -> Result<PullReport, PullError> {
    sync_ops::pull(&root, &options, &cancel, None, &mut |event| {
        let _ = events.send(sync_event(event));
    })
}

/// A line of a push or a pull as the activity list reads a line of a fetch.
fn sync_event(event: SyncEvent) -> FetchEvent {
    match event {
        SyncEvent::Progress(progress) => FetchEvent::Progress(progress),
        SyncEvent::Note(line) => FetchEvent::Note(line),
    }
}
