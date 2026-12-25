//! The only module in the desktop client that talks to Git.
//!
//! Every call blocks on child processes, so they are handed to
//! [`gpui::AppContext::background_spawn`] and never run on the UI thread. Every
//! call reads except [`run_write`] and [`commit`], the two entry points that
//! change a repository: the former runs the jobs the session queued and nothing
//! else, the latter commits the index with the message the user finished.

use std::{fmt, path::PathBuf};

use pitui_core::{CommitHash, GitPath};
use pitui_git::GitFailure;
use pitui_git::desktop::patch_io::{
    self, ChosenLines, CommitRange, Exported, PatchError, PatchPreview,
};
use pitui_git::desktop::{
    CommitContext, CommitError, CommitReport, CommitRequest, Comparison, Details, DiffEnd,
    HistoryPage, InitError, InitOptions, InitReport, MAX_PATCH_BYTES, PatchOptions, PatchText,
    RepoSummary, ScanError, ScanLimits, ScanOutcome, Snapshot,
    blob::{self, BlobRead},
    discard,
    discovery::Repository,
    search::{SearchError, SearchOutcome, SearchQuery},
    select,
};

/// Why a selection of lines was not applied, as [`WriteFailure::Selection`]
/// carries it.
use pitui_git::desktop::select::SelectionError;

/// The patch queries of `pitui_git::desktop::patch`, under a name of their
/// own so the wrapper below can keep the obvious one.
use pitui_git::desktop::patch as patches;

use crate::diff_state::PatchRequest;
use crate::patches::ExportRequest;
use crate::state::{LoadRequest, PageRequest, WriteJob};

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
}

impl fmt::Display for WriteFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Selection(error) => write!(formatter, "{error}"),
            Self::Patch(error) => write!(formatter, "{error}"),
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
    }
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
    }
}

/// Asks Git what the `patch` would do to the worktree at `root` — which paths,
/// which lines, whether it applies, and whether it would go through `git am`
/// — before anything is written; see [`pitui_git::desktop::patch_io::inspect`].
pub async fn preview(root: PathBuf, patch: Vec<u8>) -> Result<PatchPreview, PatchError> {
    patch_io::inspect(&root, &patch)
}

/// What [`load_with_context`] brought back: the snapshot, and the commit
/// context of the worktree it named. `context` is `None` when the snapshot
/// failed — there is no repository to ask then — and `Err` when the repository
/// is there but cannot say what a commit would contain.
pub struct Loaded {
    pub snapshot: Result<Snapshot, GitFailure>,
    pub context: Option<Result<CommitContext, GitFailure>>,
}

/// [`load`] followed by the commit context of the worktree the snapshot named,
/// so one refresh brings the working tree and everything the commit editor
/// shows: the commit an amend would replace, what the index holds, whether Git
/// knows who is committing. The context is asked for only once the snapshot
/// landed, and from the root it reported rather than from the directory the
/// request named, so a repository reached through a symlink is asked once.
pub async fn load_with_context(request: LoadRequest) -> Loaded {
    let snapshot = load(request).await;
    let context = match &snapshot {
        Ok(snapshot) => Some(commit_context(snapshot.root.clone()).await),
        Err(_) => None,
    };
    Loaded { snapshot, context }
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
