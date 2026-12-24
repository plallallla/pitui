//! The only module in the desktop client that talks to Git.
//!
//! Every call blocks on child processes, so they are handed to
//! [`gpui::AppContext::background_spawn`] and never run on the UI thread. Every
//! call reads except [`write`] and [`commit`], the two entry points that change
//! a repository: the former runs the requests the session queued and nothing
//! else, the latter commits the index with the message the user finished.

use std::path::PathBuf;

use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::{
    CommitContext, CommitError, CommitReport, CommitRequest, Comparison, Details, DiffEnd,
    HistoryPage, InitError, InitOptions, InitReport, MAX_PATCH_BYTES, PatchOptions, PatchText,
    RepoSummary, ScanError, ScanLimits, ScanOutcome, Snapshot, WriteReport, WriteRequest,
    discovery::Repository,
    search::{SearchError, SearchOutcome, SearchQuery},
};

/// The patch queries of `pitui_git::desktop::patch`, under a name of their
/// own so the wrapper below can keep the obvious one.
use pitui_git::desktop::patch as patches;

use crate::diff_state::PatchRequest;
use crate::state::{LoadRequest, PageRequest};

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

/// The one write entry point of the client: [`pitui_git::desktop::write`] on
/// the worktree at `root`. Every path of the request was pre-checked and
/// reaches Git as NUL-separated raw bytes on stdin, never as a shell string,
/// so no file name can act as a pattern or an option.
pub async fn write(root: PathBuf, request: WriteRequest) -> Result<WriteReport, GitFailure> {
    pitui_git::desktop::write(&root, &request)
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

/// The commits of the worktree at `root` that match `query`; see
/// [`pitui_git::desktop::search::search`]. Every field of the query is text
/// the user typed and nothing else: the search crate treats none of it as a
/// revision, a range, an option or a pathspec, and refuses what it cannot
/// pass to Git before anything runs.
pub async fn search(root: PathBuf, query: SearchQuery) -> Result<SearchOutcome, SearchError> {
    pitui_git::desktop::search::search(&root, &query)
}
