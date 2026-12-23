//! The only module in the desktop client that talks to Git.
//!
//! Every call blocks on child processes, so they are handed to
//! [`gpui::AppContext::background_spawn`] and never run on the UI thread. The
//! desktop client is read-only: nothing here writes to a repository.

use std::path::PathBuf;

use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::{
    Comparison, Details, DiffEnd, HistoryPage, MAX_PATCH_BYTES, PatchOptions, PatchText, Snapshot,
    discovery::Repository,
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

/// Loads the snapshot a refresh or a repository switch asked for. A scope
/// limits the history to the given starting points; without one every ref is
/// walked.
pub async fn load(request: LoadRequest) -> Result<Snapshot, GitFailure> {
    match &request.scope {
        Some(tips) => pitui_git::desktop::scoped_snapshot(
            &request.target,
            tips,
            request.first_parent,
            request.limit,
        ),
        None => pitui_git::desktop::snapshot(&request.target, request.first_parent, request.limit),
    }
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
