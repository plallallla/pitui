//! The only module in the desktop client that talks to Git.
//!
//! Every call blocks on child processes, so they are handed to
//! [`gpui::AppContext::background_spawn`] and never run on the UI thread. The
//! desktop client is read-only: nothing here writes to a repository.

use std::path::PathBuf;

use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::{Details, Snapshot, discovery::Repository};

/// Resolves the repository and worktree identity of `cwd`; see
/// [`pitui_git::desktop::discovery::discover`].
pub async fn discover(cwd: PathBuf) -> Result<Repository, GitFailure> {
    pitui_git::desktop::discovery::discover(&cwd)
}

pub async fn load_snapshot(target: PathBuf, limit: usize) -> Result<Snapshot, GitFailure> {
    pitui_git::desktop::snapshot(&target, limit)
}

pub async fn load_details(root: PathBuf, oid: CommitHash) -> Result<Details, GitFailure> {
    pitui_git::desktop::details(&root, &oid)
}
