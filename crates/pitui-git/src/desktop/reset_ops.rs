//! Resetting the current branch to a commit: what the reset would touch, the
//! backup ref that keeps the committed history, and the reset itself.
//!
//! [`reset_scope`] changes nothing. It counts what the three modes treat
//! differently — staged changes, unstaged changes, unmerged paths and untracked
//! files — from the same status the changes list is drawn from, so the notice
//! before a reset says in numbers what Git is about to keep and what it is about
//! to drop. Untracked files are counted because they are the ones no mode
//! touches at all: `--hard` removes changes to tracked files, and leaves every
//! untracked file where it is.
//!
//! [`reset`] moves `HEAD` and, by mode, the index and the working tree:
//! [`ResetMode::Soft`] leaves both as they were, so everything the reset put
//! between the new `HEAD` and the working tree shows up as staged;
//! [`ResetMode::Mixed`], Git's default, resets the index and keeps the working
//! tree, so the same changes show up as unstaged; [`ResetMode::Hard`] makes both
//! match the target. `--hard` is passed here and only here, and only for that
//! mode.
//!
//! `backup` names a branch [`reset`] creates at the commit `HEAD` names before
//! anything is moved, so the history the reset leaves behind keeps a name. It is
//! validated as a branch name and refused where a branch of that name exists,
//! and it is created before the reset runs: when Git cannot make it, nothing is
//! reset. The name comes from [`backup_name`], which takes the timestamp as a
//! parameter so that no clock is read where the name is built.
//! A backup ref protects committed history and nothing else. It never holds the
//! working tree or the index, so the changes a `--hard` reset discards are not
//! recoverable through it: only [`ResetMode::Soft`] and [`ResetMode::Mixed`]
//! keep them, in the index and the working tree respectively, and a file no
//! commit ever held is not in the backup either.
//!
//! The target reaches Git as a full commit id that names a commit, and — unlike
//! every other revision this module's siblings pass — without a `--` in front of
//! it, because `git reset` reads everything after a `--` as a pathspec: `git
//! reset --soft -- <commit>` answers `fatal: Cannot do soft reset with paths.`
//! The id is complete and hexadecimal, so it cannot be read as an option, a
//! range or a path. What the reset did is read from `HEAD` afterwards rather
//! than from the exit status: `HEAD` names the target afterwards or the failure
//! says what happened instead. An operation in progress, and unmerged paths with
//! no operation at all, are refused before Git runs — `git reset --hard` would
//! silently throw a stopped merge away, which is exactly what must not happen
//! from a button that says "reset".

use std::{ffi::OsString, fmt, path::Path};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{
    full_oid, is_full_oid, line, lossy,
    ongoing::{self, Progress},
    optional,
    ref_ops::{RefError, Start, branch_exists, check_name, create_branch},
    run_git, run_git_any,
    writes::{self, status_with},
};

/// The commands whose names a failure of this module reports, without an
/// object id or a path in them: those belong in what Git said.
const RESET_COMMAND: &str = "git reset [--soft|--mixed|--hard] <commit>";
const VERIFY_COMMAND: &str = "git rev-parse --verify <commit>^{commit}";
const HEAD_COMMAND: &str = "git rev-parse --verify --quiet HEAD";
const DESCRIBE_COMMAND: &str = "git log --no-walk=unsorted --format=<short, subject> <commit>";

/// `--format` of the `git log --no-walk=unsorted` that describes the commit
/// `HEAD` names: two NUL-separated fields.
const DESCRIBE_FORMAT: &str = "--format=%h%x00%s";

/// The prefix every backup ref of this client sits under, so the branch list
/// shows which ones are backups.
const BACKUP_PREFIX: &str = "backup/";

/// How a reset treats the index and the working tree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ResetMode {
    /// `HEAD` moves and nothing else does: what the reset put between the new
    /// `HEAD` and the working tree is staged afterwards.
    Soft,
    /// `HEAD` moves and the index is reset to it; the working tree keeps its
    /// changes, unstaged. Git's default.
    #[default]
    Mixed,
    /// `HEAD`, the index and the working tree all match the target. Changes to
    /// tracked files are gone; untracked files stay.
    Hard,
}

impl ResetMode {
    /// The flag `git reset` takes for this mode.
    pub fn flag(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
        }
    }

    /// The mode as a sentence names it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Mixed => "mixed",
            Self::Hard => "hard",
        }
    }
}

/// What a reset of the worktree at `root` would touch, counted.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResetScope {
    /// The commit `HEAD` names, `None` while the current branch is unborn.
    pub head: Option<CommitHash>,
    /// That commit abbreviated the way Git abbreviates it here; empty while the
    /// branch is unborn.
    pub short: String,
    /// Its subject; empty while the branch is unborn.
    pub subject: String,
    /// Paths whose change is staged: what a soft reset keeps staged and a mixed
    /// or hard reset unstages or discards.
    pub staged: usize,
    /// Paths whose change is unstaged: what a soft or mixed reset keeps and a
    /// hard reset discards.
    pub unstaged: usize,
    /// Untracked files, which no mode touches.
    pub untracked: usize,
    /// Unmerged paths, which no reset settles: a reset refuses to run over them.
    pub conflicts: usize,
}

/// Counts what a reset of the worktree at `root` would touch, changing nothing.
///
/// The counts come from the status the changes list is drawn from, so they agree
/// with what the person sees: a path both staged and unstaged counts once in
/// each, an unmerged path counts as a conflict and nowhere else, and untracked
/// files are counted one file each.
pub fn reset_scope(root: &Path) -> Result<ResetScope, ResetError> {
    let head = head(root)?;
    let (short, subject) = match &head {
        Some(head) => described(root, head)?,
        None => (String::new(), String::new()),
    };
    let changes = status_with(root, &writes::StatusOptions::default())?;
    let mut scope = ResetScope {
        head,
        short,
        subject,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        conflicts: 0,
    };
    for change in &changes {
        if change.is_conflicted() {
            scope.conflicts += 1;
        } else if change.is_untracked() {
            scope.untracked += 1;
        } else if !change.is_ignored() {
            if change.index_status != ' ' {
                scope.staged += 1;
            }
            if change.worktree_status != ' ' {
                scope.unstaged += 1;
            }
        }
    }
    Ok(scope)
}

/// The name of a backup ref: `backup/<branch or HEAD>-<now>`, with every slash
/// of the branch name replaced by a dash, since a branch may be called
/// `feature/x` and the name has to stay one component after the prefix.
///
/// `now` is passed in as `YYYYMMDD-HHMMSS`, so the name is built without reading
/// a clock and the caller decides the timestamp. Two branches whose names differ
/// only where a slash sits — `feature/x` and `feature-x` — back up to the same
/// name within one second; the second is then refused, because the ref exists.
pub fn backup_name(branch: Option<&str>, now: &str) -> String {
    let branch = branch.filter(|branch| !branch.is_empty()).unwrap_or("HEAD");
    format!("{BACKUP_PREFIX}{}-{now}", branch.replace('/', "-"))
}

/// What a reset did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResetReport {
    /// The commit `HEAD` named before the reset, `None` while the branch was
    /// unborn — which a mixed or hard reset turns into a branch that names
    /// `to`, its first commit.
    pub from: Option<CommitHash>,
    /// The commit `HEAD` names now: the target, read again after the reset.
    pub to: CommitHash,
    pub mode: ResetMode,
    /// The backup ref that was created first, when one was asked for.
    pub backup: Option<String>,
}

/// Why a reset did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResetError {
    /// The request was refused before Git ran, or names something this client
    /// will not hand over: the sentence is shown as it is.
    Options(String),
    /// The target names no commit, or something that is not one: Git's words for
    /// it.
    Unknown(String),
    /// Git already has an operation in progress, or unmerged paths with no
    /// operation at all, so nothing was reset; the sentence says what Git has in
    /// progress.
    Busy(String),
    /// The backup ref could not be created, so nothing was reset: its name, and
    /// what Git said.
    Backup { name: String, stderr: String },
    /// Git ran and refused, and `HEAD` is where it was. What Git said, and the
    /// command that said it.
    Refused {
        command: &'static str,
        stderr: String,
    },
    /// Anything else Git failed at, a reset that moved `HEAD` somewhere else
    /// included.
    Git(GitFailure),
}

impl fmt::Display for ResetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Options(reason) => write!(formatter, "{reason}"),
            Self::Unknown(reason) => write!(formatter, "{reason}"),
            Self::Busy(reason) => write!(formatter, "{reason}"),
            Self::Backup { name, stderr } => write!(
                formatter,
                "The backup ref {name:?} could not be created, so nothing was reset: {stderr}"
            ),
            Self::Refused { command, stderr } => write!(formatter, "{command}: {stderr}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for ResetError {}

impl From<GitFailure> for ResetError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Moves the current branch of the worktree at `root` to `target`, by `mode`.
///
/// `target` has to be a full commit id naming a commit, and it reaches Git as
/// exactly that, without a `--` in front of it since `git reset` reads one as
/// the start of a pathspec. A `backup` name is validated and refused where a
/// branch of that name exists, and the branch is created at the commit `HEAD`
/// names before anything moves — if Git cannot make it, nothing is reset and
/// [`ResetError::Backup`] says why. `HEAD` is read again afterwards: it names
/// the target, or the failure says what happened instead.
pub fn reset(
    root: &Path,
    target: &CommitHash,
    mode: ResetMode,
    backup: Option<&str>,
) -> Result<ResetReport, ResetError> {
    let to = commit_at(root, target)?;
    let from = head(root)?;
    refuse_busy(root)?;
    let backup = match backup.map(str::trim) {
        // A blank name is no name; `None` is how no backup is asked for.
        Some("") => {
            return Err(ResetError::Options(
                "The backup ref is named by a branch name, and this name is blank; no Git command \
                 was run"
                    .to_string(),
            ));
        }
        Some(name) => Some(create_backup(root, name, from.as_ref())?),
        None => None,
    };
    let args: Vec<OsString> = vec!["reset".into(), mode.flag().into(), to.0.clone().into()];
    // Any exit status means Git ran to the end; HEAD says what it did.
    let output = run_git_any(root, args, &[])?;
    let after = head(root)?;
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if after.as_ref() == Some(&to) {
        return Ok(ResetReport {
            from,
            to,
            mode,
            backup,
        });
    }
    if after == from {
        return Err(ResetError::Refused {
            command: RESET_COMMAND,
            stderr: if stderr.is_empty() {
                "Git said nothing about why it reset nothing".to_string()
            } else {
                stderr
            },
        });
    }
    Err(GitFailure::new(
        RESET_COMMAND,
        format!(
            "HEAD names {} after the reset instead of {}",
            after.map_or_else(|| "no commit".to_string(), |oid| oid.0),
            to.0
        ),
    )
    .into())
}

/// Creates the backup ref `name` at `head`, which has to name a commit: a branch
/// with no commit yet has nothing committed to keep.
fn create_backup(root: &Path, name: &str, from: Option<&CommitHash>) -> Result<String, ResetError> {
    let from = from.ok_or_else(|| {
        ResetError::Options(
            "The current branch has no commit yet, so there is no committed history to back up; \
             no Git command was run"
                .to_string(),
        )
    })?;
    match check_name(root, name) {
        Ok(()) => {}
        Err(RefError::Git(failure)) => return Err(failure.into()),
        Err(error) => {
            return Err(ResetError::Options(format!(
                "{name:?} is not a branch name this client hands to Git: {error}; no Git command \
                 was run"
            )));
        }
    }
    if branch_exists(root, name)? {
        return Err(ResetError::Options(format!(
            "A branch called {name:?} exists already, so it cannot be the backup; nothing was \
             reset"
        )));
    }
    // A branch at that commit, not at HEAD: nothing moves.
    create_branch(root, name, &Start::Commit(from.clone()), false).map_err(|error| {
        ResetError::Backup {
            name: name.to_string(),
            stderr: error.to_string(),
        }
    })?;
    Ok(name.to_string())
}

/// Refuses to reset over what Git already has: an operation in progress, state
/// files this client does not recognise, or unmerged paths with no operation at
/// all. `git reset --hard` would throw a stopped merge away without a word,
/// which is why this is read before anything runs rather than after.
fn refuse_busy(root: &Path) -> Result<(), ResetError> {
    match ongoing::probe(root)? {
        Progress::Running(ongoing) => Err(ResetError::Busy(format!(
            "Git has a {} in progress, so nothing can be reset; continue or abort it first",
            ongoing.operation.noun()
        ))),
        Progress::Unrecognized { detail } => Err(ResetError::Busy(format!(
            "Git's in-progress state is not recognised ({detail}), so nothing can be reset"
        ))),
        Progress::None => {
            let count = ongoing::conflicts(root)?.len();
            if count == 0 {
                return Ok(());
            }
            Err(ResetError::Busy(format!(
                "{count} {} still unmerged with no operation in progress, so nothing can be \
                 reset; mark {} resolved first",
                if count == 1 { "path is" } else { "paths are" },
                if count == 1 { "it" } else { "them" }
            )))
        }
    }
}

/// The commit a full object id names, or Git's words for why it names none: an
/// id that is not a full one is refused before Git runs, since this client hands
/// Git nothing else.
fn commit_at(root: &Path, target: &CommitHash) -> Result<CommitHash, ResetError> {
    if !is_full_oid(&target.0) {
        return Err(ResetError::Options(format!(
            "{} is not a full commit id, so this client will not hand it to Git; no Git command \
             was run",
            target.0
        )));
    }
    // The `^{commit}` suffix keeps a blob or tree object id from being read as
    // file contents instead of a commit.
    let named = format!("{}^{{commit}}", target.0);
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
    let found = line(&output.stdout);
    if !is_full_oid(&found) {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ResetError::Unknown(if stderr.is_empty() {
            format!("Git has no commit {} in this repository", target.0)
        } else {
            format!(
                "Git has no commit {} in this repository: {stderr}",
                target.0
            )
        }));
    }
    Ok(full_oid(VERIFY_COMMAND, &found)?)
}

/// The commit `HEAD` names, `None` while the current branch is unborn.
fn head(root: &Path) -> Result<Option<CommitHash>, ResetError> {
    Ok(
        optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?
            .map(|oid| full_oid(HEAD_COMMAND, &oid))
            .transpose()?,
    )
}

/// Abbreviation and subject of `oid` as Git describes them.
fn described(root: &Path, oid: &CommitHash) -> Result<(String, String), ResetError> {
    let output = run_git(
        root,
        [
            "log",
            "--no-walk=unsorted",
            // A signature or a note would be printed above or below the subject.
            "--no-show-signature",
            "--no-notes",
            DESCRIBE_FORMAT,
            oid.0.as_str(),
        ],
        &[0],
        &[],
    )?;
    let mut fields = output
        .stdout
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default()
        .splitn(2, |byte| *byte == 0);
    let short = fields.next().unwrap_or_default();
    let subject = fields.next().unwrap_or_default();
    if short.is_empty() {
        return Err(GitFailure::new(DESCRIBE_COMMAND, "Git printed no commit").into());
    }
    Ok((lossy(short), lossy(subject)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_name_replaces_the_slashes_of_a_branch() {
        assert_eq!(
            backup_name(Some("main"), "20261226-071500"),
            "backup/main-20261226-071500"
        );
        assert_eq!(
            backup_name(Some("feature/x"), "20261226-071500"),
            "backup/feature-x-20261226-071500"
        );
        assert_eq!(
            backup_name(Some("a/b/c"), "20261226-071500"),
            "backup/a-b-c-20261226-071500"
        );
    }

    #[test]
    fn a_backup_name_falls_back_to_head() {
        assert_eq!(
            backup_name(None, "20261226-071500"),
            "backup/HEAD-20261226-071500"
        );
        assert_eq!(
            backup_name(Some(""), "20261226-071500"),
            "backup/HEAD-20261226-071500"
        );
        // The timestamp is the caller's: nothing is read here.
        assert_eq!(backup_name(None, "x"), "backup/HEAD-x");
    }

    #[test]
    fn every_mode_names_its_flag() {
        assert_eq!(
            (ResetMode::Soft.flag(), ResetMode::Soft.name()),
            ("--soft", "soft")
        );
        assert_eq!(
            (ResetMode::Mixed.flag(), ResetMode::Mixed.name()),
            ("--mixed", "mixed")
        );
        assert_eq!(
            (ResetMode::Hard.flag(), ResetMode::Hard.name()),
            ("--hard", "hard")
        );
        assert_eq!(ResetMode::default(), ResetMode::Mixed);
    }

    #[test]
    fn errors_are_one_sentence_each() {
        assert_eq!(
            ResetError::Options("nothing selected".into()).to_string(),
            "nothing selected"
        );
        assert_eq!(
            ResetError::Unknown("Git has no commit x".into()).to_string(),
            "Git has no commit x"
        );
        assert_eq!(
            ResetError::Busy("Git has a merge in progress".into()).to_string(),
            "Git has a merge in progress"
        );
        assert_eq!(
            ResetError::Backup {
                name: "backup/main-20261226-071500".into(),
                stderr: "fatal: cannot lock ref".into(),
            }
            .to_string(),
            "The backup ref \"backup/main-20261226-071500\" could not be created, so nothing was \
             reset: fatal: cannot lock ref"
        );
        assert_eq!(
            ResetError::Refused {
                command: RESET_COMMAND,
                stderr: "fatal: nope".into(),
            }
            .to_string(),
            format!("{RESET_COMMAND}: fatal: nope")
        );
        let failure: ResetError = GitFailure::new(HEAD_COMMAND, "x").into();
        assert_eq!(failure.to_string(), format!("{HEAD_COMMAND}: x"));
        assert!(std::error::Error::source(&failure).is_none());
    }
}
