//! The only module in the desktop client that talks to Git.
//!
//! Both calls block on child processes, so they are handed to
//! [`gpui::AppContext::background_spawn`] and never run on the UI thread. The
//! desktop client is read-only: nothing here writes to a repository.

use std::path::PathBuf;

use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::{Details, Snapshot};

pub async fn load_snapshot(target: PathBuf, limit: usize) -> Result<Snapshot, GitFailure> {
    pitui_git::desktop::snapshot(&target, limit)
}

pub async fn load_details(root: PathBuf, oid: CommitHash) -> Result<Details, GitFailure> {
    pitui_git::desktop::details(&root, &oid)
}
