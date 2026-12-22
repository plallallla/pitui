//! Repository and worktree identity for the desktop client.
//!
//! Every value is what Git itself reports for the directory the caller opened;
//! nothing is derived from the spelling of that path, so a subdirectory, a
//! symlink or a `..` segment all resolve to the same identity. [`RepoId`] is
//! the canonical common-dir that every worktree of one repository shares, and
//! [`WorktreeId`] is the canonical git-dir of one worktree.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{full_oid, line, optional, path_from_bytes, run, strip_newline};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Repository {
    /// Physical worktree root as Git reports it; `None` for a bare repository.
    pub root: Option<PathBuf>,
    /// This worktree's own git-dir: `.git`, or `.git/worktrees/<name>` for a
    /// linked worktree.
    pub git_dir: PathBuf,
    /// Directory shared by every worktree: refs, objects and config.
    pub common_dir: PathBuf,
    pub object_format: ObjectFormat,
    pub head: Head,
}

impl Repository {
    pub fn is_bare(&self) -> bool {
        self.root.is_none()
    }

    /// Identity shared by every worktree of one repository.
    pub fn repo_id(&self) -> RepoId {
        RepoId(canonical(&self.common_dir))
    }

    /// Identity of this worktree alone.
    pub fn worktree_id(&self) -> WorktreeId {
        WorktreeId(canonical(&self.git_dir))
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RepoId(PathBuf);

impl RepoId {
    /// Rebuilds a key from a stored common-dir path, for example one read
    /// back from a saved session. The directory may have moved since, so a
    /// restored key must be confirmed against [`discover`] before use.
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        RepoId(path.into())
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct WorktreeId(PathBuf);

impl WorktreeId {
    /// Rebuilds a key from a stored git-dir path; see [`RepoId::from_path`].
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        WorktreeId(path.into())
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Head {
    /// `HEAD` points at a ref that has commits. The reference is the full ref
    /// name, `refs/heads/main` for a normal checkout.
    Attached { reference: String, oid: CommitHash },
    /// `HEAD` points at a ref that has no commit yet.
    Unborn { reference: String },
    /// `HEAD` holds an object id directly.
    Detached(CommitHash),
}

/// Resolves the identity of the repository that contains `cwd`.
///
/// A directory outside any repository, or one Git refuses to read, is an
/// error; nothing is initialized or repaired.
pub fn discover(cwd: &Path) -> Result<Repository, GitFailure> {
    let bare = matches!(
        line(&run(cwd, ["rev-parse", "--is-bare-repository"])?.stdout).as_str(),
        "true"
    );
    let root = if bare {
        None
    } else {
        Some(absolute_path(
            cwd,
            "git rev-parse --show-toplevel",
            ["rev-parse", "--show-toplevel"],
        )?)
    };
    let git_dir = absolute_path(
        cwd,
        "git rev-parse --absolute-git-dir",
        ["rev-parse", "--absolute-git-dir"],
    )?;
    let common_dir = absolute_path(
        cwd,
        "git rev-parse --path-format=absolute --git-common-dir",
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let object_format =
        match line(&run(cwd, ["rev-parse", "--show-object-format"])?.stdout).as_str() {
            "sha1" => ObjectFormat::Sha1,
            "sha256" => ObjectFormat::Sha256,
            other => {
                return Err(GitFailure::new(
                    "git rev-parse --show-object-format",
                    format!("Git reported an unknown object format {other:?}"),
                ));
            }
        };
    let reference = optional(cwd, ["symbolic-ref", "--quiet", "HEAD"])?;
    let oid = optional(cwd, ["rev-parse", "--verify", "--quiet", "HEAD"])?
        .map(|oid| full_oid("git rev-parse --verify HEAD", &oid))
        .transpose()?;
    let head = match (reference, oid) {
        (Some(reference), Some(oid)) => Head::Attached { reference, oid },
        (Some(reference), None) => Head::Unborn { reference },
        (None, Some(oid)) => Head::Detached(oid),
        (None, None) => {
            return Err(GitFailure::new(
                "git rev-parse --verify HEAD",
                "HEAD points at neither a reference nor an object",
            ));
        }
    };

    Ok(Repository {
        root,
        git_dir,
        common_dir,
        object_format,
        head,
    })
}

fn absolute_path<I, S>(cwd: &Path, command: &str, args: I) -> Result<PathBuf, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = run(cwd, args)?;
    let path = strip_newline(&output.stdout);
    let path = path_from_bytes(path);
    if !path.is_absolute() {
        return Err(GitFailure::new(
            command,
            format!("Git returned a non-absolute path {:?}", path.display()),
        ));
    }
    Ok(path)
}

/// Resolves symlinks and casing so two spellings of one directory compare
/// equal. A path the operating system can no longer resolve keeps its
/// spelling, so a repository moved away still produces a comparable key.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
