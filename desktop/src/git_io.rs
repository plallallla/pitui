//! The only module in the desktop client that talks to Git.
//!
//! Every call blocks on child processes, so they are handed to
//! [`gpui::AppContext::background_spawn`] and never run on the UI thread. Every
//! call reads except [`write`], the one entry point that changes a repository;
//! it runs the requests the session queued and nothing else.

use std::path::PathBuf;

use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::{
    Comparison, Details, DiffEnd, HistoryPage, MAX_PATCH_BYTES, PatchOptions, PatchText, Snapshot,
    WriteReport, WriteRequest, discovery::Repository,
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
