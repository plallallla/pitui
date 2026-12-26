//! Moving patches across the boundary of a repository: out through
//! [`export_worktree`], [`export_file`], [`export_selection`] and
//! [`export_commits`], in through [`inspect`] and [`import`].
//!
//! An exported patch is whatever Git printed, byte for byte, or a patch built
//! from those bytes by [`super::select::partial_patch`]; nothing here rebuilds a
//! patch from decoded text, because a file in any encoding and a file with CRLF
//! line endings have to arrive at the other end the way they left. A patch that
//! would be cut at [`MAX_PATCH_IO_BYTES`] is refused rather than exported: the
//! view can show a cut patch with a notice, but a patch on disk that silently
//! lacks its last lines is applied as if it were whole.
//!
//! Everything a patch names stays inside the patch. [`import`] hands it to Git
//! on stdin and no path of it ever becomes an argument, so `a/../escape.txt` or
//! a name that reads as an option is for Git to refuse, which it does: the
//! `git apply --check` of [`inspect`] answers before anything is written, and
//! the same command then runs for real — all of it or none of it, never
//! `--reject`. `--whitespace=nowarn` goes with every `apply` and every `am`, so
//! a repository `apply.whitespace=fix` cannot rewrite the content being
//! imported.
//!
//! `git am` is the one command here that can stop half-way, and it leaves
//! `.git/rebase-apply` behind whether it hit a conflict or refused to start at
//! all (a dirty index); the next `git am` would refuse to run while it exists.
//! [`import`] therefore records `HEAD` first, runs `git am --abort` after any
//! failure — its own failure is ignored, since there may be nothing to abort —
//! and checks that `HEAD` is where it was before reporting
//! [`PatchError::Aborted`].
//!
//! [`export_worktree`] is the whole working tree as one applicable patch: what
//! the index and the files on disk hold beyond `HEAD`, then every untracked file
//! as an addition, so that applying the export to a copy of the repository at
//! the same commit loses no new file. An untracked file is read the way the view
//! reads it ([`super::patch::untracked_patch`]); a binary one, one whose bytes
//! are not UTF-8 (which that reading shows replaced) or one whose name that
//! reading does not escape for `git apply` (a space, a quote, anything outside
//! printable ASCII) goes through Git's own `--no-index` diff of the file
//! against nothing instead, which keeps every byte and prints a
//! `GIT binary patch` where one is needed.

use std::{ffi::OsString, fmt, path::Path};

use pitui_core::{CommitHash, GitPath, unquote_path};

use crate::GitFailure;

use super::{
    DiffEnd, empty_tree, full_oid, is_full_oid, lossy, optional,
    patch::{PatchOptions, PatchText, patch_with_limit, untracked_patch},
    run_git,
    select::{LineSelection, SelectionError, SelectionSide, partial_patch},
    stash_ops::{self, Stash, StashError},
};

/// The most a patch may hold that this module reads or writes.
pub const MAX_PATCH_IO_BYTES: usize = 16 * 1024 * 1024;

/// The command the tracked half of [`export_worktree`] runs, as a failure of
/// that half names it.
const DIFF_COMMAND: &str = "git diff --binary --no-color --no-ext-diff --no-textconv <base> --";

/// The command [`export_commits`] runs.
const FORMAT_COMMAND: &str = "git format-patch --stdout";

/// The command [`inspect`] asks whether a patch applies.
const CHECK_COMMAND: &str = "git apply --check --whitespace=nowarn -";

/// The command [`import`] runs in [`ImportMode::Commit`].
const AM_COMMAND: &str = "git am --whitespace=nowarn";

/// The command [`export_commits`] asks whether one commit is an ancestor of
/// another.
const ANCESTOR_COMMAND: &str = "git merge-base --is-ancestor <base> <tip>";
const STASH_COMMAND: &str = "git stash show -p --binary [--include-untracked] <entry>";

/// What a byte that is not UTF-8 became in [`PatchText::text`].
const NOT_UTF8_REPLACEMENT: char = '\u{FFFD}';

/// Why a patch that holds bytes the reader shows replaced is not exported.
const NOT_UTF8: &str = "The patch holds bytes that are not UTF-8, which this client reads replaced, so \
     exporting it would write the replacement into the copy.";

/// How one path appears in a patch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PatchStatus {
    Added,
    Modified,
    Deleted,
    /// `rename from`/`rename to`, with or without a change of content.
    Renamed,
    /// `copy from`/`copy to`.
    Copied,
}

/// A path a patch touches.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchPath {
    pub path: GitPath,
    pub status: PatchStatus,
}

/// A patch on its way out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Exported {
    /// The complete patch, as Git printed it.
    pub bytes: Vec<u8>,
    /// What it touches, in patch order, each path once.
    pub paths: Vec<PatchPath>,
    /// How many commits the mailbox carries; 0 for a plain diff.
    pub commits: usize,
}

/// Which commits [`export_commits`] writes out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitRange {
    /// One commit, as `git format-patch -1`.
    One(CommitHash),
    /// Every commit reachable from `tip` but not from `base`, oldest first, as
    /// `git format-patch base..tip`.
    Since { base: CommitHash, tip: CommitHash },
}

/// Everything the working tree and index hold that `HEAD` does not, as one
/// applicable patch: tracked changes as `git diff --binary HEAD` (against the
/// empty tree while the branch has no commit), then every untracked file
/// (`git ls-files --others --exclude-standard -z`) as an addition, so that
/// applying the patch to a copy of the repository loses no new file.
///
/// The base is `HEAD`'s object id as it was read, not the name, so a commit made
/// while the export runs cannot move it under the diff. Nothing is ever exported
/// in part: an untracked file whose patch the reader would cut at
/// [`MAX_PATCH_IO_BYTES`] is [`PatchError::Truncated`], a sum of patches past
/// that limit is [`PatchError::TooLarge`] with the length, and a tracked diff
/// past it fails as the Git read it is (the client reads no more of one answer),
/// all before anything is written. [`PatchError::NothingToExport`] when there is
/// no change at all. An untracked file that the reader cannot hand on as it is
/// (binary, not UTF-8, or named so that its header would not apply) is printed
/// by `git diff --no-index /dev/null <file>` instead, which is the one way Git
/// itself writes an addition of those bytes; a name that starts with a dash
/// cannot be given to that command, so it is refused before Git runs.
pub fn export_worktree(root: &Path) -> Result<Exported, PatchError> {
    let head = head(root)?;
    let mut bytes = tracked_diff(root, head.as_ref())?;
    for path in untracked_paths(root)? {
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        bytes.extend(untracked_addition(root, &path)?);
        if bytes.len() > MAX_PATCH_IO_BYTES {
            return Err(PatchError::TooLarge(bytes.len()));
        }
    }
    if bytes.is_empty() {
        return Err(PatchError::NothingToExport);
    }
    exported(bytes)
}

/// The whole patch of one file exactly as the viewer asked for it, read with
/// [`MAX_PATCH_IO_BYTES`] as its limit.
///
/// `(DiffEnd::EmptyTree, DiffEnd::Worktree)` is an untracked file, which no
/// diff of Git's lists, so it is read from the working tree through
/// [`untracked_patch`] — or through `git diff --no-index` when the file is
/// binary, not UTF-8 or named in a way that header does not escape, as
/// [`export_worktree`] reads it; any other pair of ends goes through
/// [`super::patch::patch_with_limit`], with the context `options` asks for. A
/// patch that would be cut at the limit is [`PatchError::Truncated`], an empty
/// patch is [`PatchError::NothingToExport`], and one that holds bytes that are
/// not UTF-8 — which the reader shows replaced — is refused rather than
/// exported with the replacement in it.
pub fn export_file(
    root: &Path,
    base: &DiffEnd,
    target: &DiffEnd,
    path: &GitPath,
    options: &PatchOptions,
) -> Result<Exported, PatchError> {
    let text = if *base == DiffEnd::EmptyTree && *target == DiffEnd::Worktree {
        let text = untracked_patch(root, path, MAX_PATCH_IO_BYTES)?;
        if text.truncated {
            return Err(PatchError::Truncated);
        }
        if !plain_name(path) || text.binary || text.text.contains(NOT_UTF8_REPLACEMENT) {
            return match no_index_patch(root, path)? {
                Some(bytes) => exported(bytes),
                None => exported(text.text.into_bytes()),
            };
        }
        text
    } else {
        let text = patch_with_limit(root, base, target, path, options, MAX_PATCH_IO_BYTES)?;
        if text.truncated {
            return Err(PatchError::Truncated);
        }
        text
    };
    if text.text.is_empty() {
        return Err(PatchError::NothingToExport);
    }
    if text.text.contains(NOT_UTF8_REPLACEMENT) {
        return Err(PatchError::Git(GitFailure::new(
            "git diff --unified=<context> <base> <target> -- <path>",
            NOT_UTF8,
        )));
    }
    exported(text.text.into_bytes())
}

/// The lines chosen in one file's patch, as the view showed them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChosenLines {
    /// The ends the patch was shown between: whatever pair the viewer had on
    /// screen, from the index against the working tree to a commit against its
    /// parent. `(DiffEnd::EmptyTree, DiffEnd::Worktree)` is an untracked file.
    pub base: DiffEnd,
    pub target: DiffEnd,
    pub path: GitPath,
    /// The options the patch was shown with, so it is read again exactly as it
    /// was: the fingerprint is of the text, and the context is part of the text.
    pub options: PatchOptions,
    pub selection: LineSelection,
    /// `PatchText::fingerprint()` of the patch the selection was made on.
    pub fingerprint: u64,
}

/// The patch that changes exactly the lines chosen in one file, in the forward
/// direction: what [`partial_patch`] builds with [`SelectionSide::Stage`],
/// whichever side the selection was made on. Applied to a copy of the file as
/// the patch's old side holds it, it makes exactly the file the chosen lines
/// make of it, and nothing else.
///
/// The patch is read again exactly as the view showed it — the same ends and
/// the same options, [`MAX_PATCH_IO_BYTES`] as the limit — and its fingerprint
/// must equal `chosen.fingerprint`, else
/// [`PatchError::Selection`]`(`SelectionError::Stale`): the user chose lines
/// on a patch they were shown, and a file that changed since would export lines
/// they never saw. A patch cut at the limit is [`PatchError::Truncated`]; an
/// empty one is [`PatchError::NothingToExport`]; one that is binary, renamed or
/// not UTF-8 is refused the way [`super::select::apply`] refuses it. A context
/// of zero lines exports hunks without context, which `git apply` takes only
/// with `--unidiff-zero`.
pub fn export_selection(root: &Path, chosen: &ChosenLines) -> Result<Exported, PatchError> {
    let text = read_chosen(root, chosen).map_err(PatchError::Selection)?;
    if text.truncated {
        return Err(PatchError::Truncated);
    }
    if text.text.is_empty() {
        return Err(PatchError::NothingToExport);
    }
    if text.text.contains(NOT_UTF8_REPLACEMENT) {
        return Err(PatchError::Selection(SelectionError::WholeFileOnly(
            NOT_UTF8.to_string(),
        )));
    }
    if text.fingerprint() != chosen.fingerprint {
        return Err(PatchError::Selection(SelectionError::Stale));
    }
    let bytes = partial_patch(
        text.text.as_bytes(),
        &chosen.selection,
        SelectionSide::Stage,
    )
    .map_err(PatchError::Selection)?;
    exported(bytes)
}

/// The patch the lines were chosen on, read the way the view reads it: an
/// untracked file from the working tree ([`untracked_patch`]), which no diff
/// of Git's lists, any other pair of ends from Git with the options the view
/// asked for.
fn read_chosen(root: &Path, chosen: &ChosenLines) -> Result<PatchText, SelectionError> {
    if chosen.base == DiffEnd::EmptyTree && chosen.target == DiffEnd::Worktree {
        Ok(untracked_patch(root, &chosen.path, MAX_PATCH_IO_BYTES)?)
    } else {
        Ok(patch_with_limit(
            root,
            &chosen.base,
            &chosen.target,
            &chosen.path,
            &chosen.options,
            MAX_PATCH_IO_BYTES,
        )?)
    }
}

/// `git format-patch --stdout` of `range`, as a mailbox: one entry per commit
/// with its author and message, oldest first, `--binary` on as Git has it by
/// default.
///
/// Both ids of a range have to be full object ids, so a name, a range or a path
/// can never reach Git as a revision; anything else is a
/// [`PatchError::Git`] naming the command. `Since` is refused when `base` is
/// not an ancestor of `tip` (`git merge-base --is-ancestor`) and when the two
/// are the same commit, since the range between them is empty; both are
/// [`PatchError::NotAncestor`] with a sentence saying which.
pub fn export_commits(root: &Path, range: &CommitRange) -> Result<Exported, PatchError> {
    let args: Vec<OsString> = match range {
        CommitRange::One(oid) => {
            require_full(oid)?;
            vec![
                OsString::from("format-patch"),
                OsString::from("--stdout"),
                OsString::from("-1"),
                OsString::from(&oid.0),
            ]
        }
        CommitRange::Since { base, tip } => {
            require_full(base)?;
            require_full(tip)?;
            if base == tip {
                return Err(PatchError::NotAncestor(format!(
                    "{base} is the same commit as {tip}, so there is nothing between them"
                )));
            }
            let output = run_git(
                root,
                [
                    OsString::from("merge-base"),
                    OsString::from("--is-ancestor"),
                    OsString::from(&base.0),
                    OsString::from(&tip.0),
                ],
                &[0, 1],
                &[],
            )?;
            if output.status.code() == Some(1) {
                return Err(PatchError::NotAncestor(format!(
                    "{base} is not an ancestor of {tip}"
                )));
            }
            vec![
                OsString::from("format-patch"),
                OsString::from("--stdout"),
                OsString::from(format!("{}..{}", base.0, tip.0)),
            ]
        }
    };
    let output = run_git(root, args, &[0], &[])?;
    exported(output.stdout)
}

/// A stash entry as one applicable patch, as [`stash_ops::patch`] prints it:
/// `git stash show -p --binary --include-untracked <entry>` with the untracked
/// files when the entry holds any. The paths are read off the diff. An entry
/// that is no longer in the list, a Git refusal and a patch past
/// [`MAX_PATCH_IO_BYTES`] are [`PatchError::Stash`], the stash module's own
/// words.
pub fn export_stash(
    root: &Path,
    stash: &Stash,
    include_untracked: bool,
) -> Result<Exported, PatchError> {
    let text = stash_ops::patch(root, stash, include_untracked).map_err(PatchError::Stash)?;
    exported(text.into_bytes())
}

/// What a patch looks like before anything is applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchPreview {
    pub paths: Vec<PatchPath>,
    /// Lines added and removed inside the hunks (never counting the `---`/`+++`
    /// headers).
    pub additions: u32,
    pub deletions: u32,
    /// The `Subject:` line of every commit in a mailbox, in order, without its
    /// `[PATCH n/m]` prefix; empty for a plain diff.
    pub subjects: Vec<String>,
    /// Any `GIT binary patch` or `Binary files … differ` in it.
    pub binary: bool,
    /// `git apply --check --whitespace=nowarn` against the working tree:
    /// `Ok` when it applies, `Err` with Git's own stderr otherwise.
    pub applies: Result<(), String>,
    /// `git apply --check --index --whitespace=nowarn`: what creating commits
    /// from it needs (git am applies to the index and refuses a dirty one);
    /// `Err` with the stderr otherwise.
    pub commits_cleanly: Result<(), String>,
}

/// Parses `patch` without Git (paths, statuses, counts, subjects, binary) and
/// asks Git whether it applies, touching nothing.
///
/// More than [`MAX_PATCH_IO_BYTES`] is [`PatchError::TooLarge`] before Git runs,
/// and input without a `diff --git` line is [`PatchError::NotAPatch`] — a
/// mailbox whose commits change nothing is that too. Paths are read off the
/// `--- a/…`/`+++ b/…` lines (anything from a TAB on dropped, `/dev/null`
/// meaning the other side, a C-quoted name decoded), off `rename to`/`copy to`
/// for a rename or a copy, and off the `diff --git` line for a header that
/// prints neither, as a mode change or an empty new file does. A line counts as
/// a header only where one can be: a hunk is left exactly when the line counts
/// of its `@@` header are used up, so a line of content that reads
/// `diff --git` is never mistaken for the next file.
pub fn inspect(root: &Path, patch: &[u8]) -> Result<PatchPreview, PatchError> {
    if patch.len() > MAX_PATCH_IO_BYTES {
        return Err(PatchError::TooLarge(patch.len()));
    }
    let parsed = parse(patch);
    if !parsed.diff {
        return Err(PatchError::NotAPatch);
    }
    let applies = check(root, patch, false);
    let commits_cleanly = check(root, patch, true);
    Ok(PatchPreview {
        paths: parsed.paths,
        additions: parsed.additions,
        deletions: parsed.deletions,
        subjects: parsed.subjects,
        binary: parsed.binary,
        applies,
        commits_cleanly,
    })
}

/// `git apply --check` of the patch on `root`, with `--index` when `index` is
/// set: Git's stderr when it would not apply, nothing when it would.
fn check(root: &Path, patch: &[u8], index: bool) -> Result<(), String> {
    let mut args = vec![
        OsString::from("apply"),
        OsString::from("--check"),
        OsString::from("--whitespace=nowarn"),
    ];
    if index {
        args.insert(2, OsString::from("--index"));
    }
    args.push(OsString::from("-"));
    run_git(root, args, &[0], patch)
        .map(|_| ())
        .map_err(|failure| failure.stderr)
}

/// What [`import`] does with the patch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportMode {
    /// `git apply --whitespace=nowarn` to the working tree: all of it or none
    /// of it, the index untouched.
    Apply,
    /// `git am --whitespace=nowarn`: one commit per mailbox entry with the
    /// author and message the patch carries. Requires at least one commit in
    /// the mailbox ([`PatchError::NotAMailbox`]).
    Commit,
}

/// What [`import`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportReport {
    /// How many paths the patch touches.
    pub paths: usize,
    /// The commits created, oldest first; empty for [`ImportMode::Apply`].
    pub commits: Vec<CommitHash>,
    /// A sentence for a notice, for example `Applied the patch to 3 files.`
    pub message: String,
}

/// Applies or commits `patch` to the worktree at `root`.
///
/// [`inspect`] runs first, so an oversized input, a non-patch and a non-mailbox
/// (for [`ImportMode::Commit`]) are refused before anything else, and the check
/// that matters for the mode — `applies` for [`ImportMode::Apply`],
/// `commits_cleanly` for [`ImportMode::Commit`] — refuses with
/// [`PatchError::Refused`] carrying Git's stderr. Only then does the same
/// command run for real, with the patch on stdin: `git apply` is atomic, and
/// `git am` is made atomic by the abort described in the module doc, after
/// which [`PatchError::Aborted`] says the repository is as it was.
pub fn import(root: &Path, patch: &[u8], mode: ImportMode) -> Result<ImportReport, PatchError> {
    let preview = inspect(root, patch)?;
    // `git am` takes a plain diff for a commit without an author and fails on
    // that, which says nothing about what the user got wrong.
    if mode == ImportMode::Commit && preview.subjects.is_empty() {
        return Err(PatchError::NotAMailbox);
    }
    let checked = match mode {
        ImportMode::Apply => &preview.applies,
        ImportMode::Commit => &preview.commits_cleanly,
    };
    if let Err(stderr) = checked {
        return Err(PatchError::Refused(stderr.clone()));
    }
    let paths = preview.paths.len();
    let commits = match mode {
        ImportMode::Apply => {
            run_git(root, ["apply", "--whitespace=nowarn", "-"], &[0], patch)?;
            Vec::new()
        }
        ImportMode::Commit => am(root, patch)?,
    };
    let message = if commits.is_empty() {
        format!("Applied the patch to {}.", tally(paths, "file", "files"))
    } else {
        format!(
            "Created {} from the patch.",
            tally(commits.len(), "commit", "commits")
        )
    };
    Ok(ImportReport {
        paths,
        commits,
        message,
    })
}

/// `1 file` or `3 files`: the count in front of the noun it goes with.
fn tally(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// Why a patch was not moved.
#[derive(Debug)]
pub enum PatchError {
    /// The patch holds no diff at all.
    NotAPatch,
    /// [`ImportMode::Commit`] on a patch that is not a mailbox.
    NotAMailbox,
    /// Nothing differs, so there is nothing to export.
    NothingToExport,
    /// Larger than [`MAX_PATCH_IO_BYTES`]: the length.
    TooLarge(usize),
    /// The reader cut the patch at its limit, so an export would lose lines.
    Truncated,
    /// `base` is not an ancestor of `tip`, with Git's or our sentence.
    NotAncestor(String),
    /// The patch does not apply; Git's stderr.
    Refused(String),
    /// `git am` stopped and was aborted; what Git said. The repository is as it
    /// was.
    Aborted(String),
    /// The selection was made on a patch that changed since.
    Selection(SelectionError),
    /// The stash entry could not be shown: dropped elsewhere, refused by Git,
    /// or too large.
    Stash(StashError),
    Git(GitFailure),
}

impl PatchError {
    /// The Git command a notice names for this failure: the one that refused,
    /// or the one that would have run.
    pub fn command(&self) -> &str {
        match self {
            Self::Git(failure) => &failure.command,
            Self::Selection(SelectionError::Git(failure)) => &failure.command,
            Self::NothingToExport | Self::Truncated => DIFF_COMMAND,
            Self::NotAncestor(_) => ANCESTOR_COMMAND,
            Self::Aborted(_) => AM_COMMAND,
            Self::Stash(_) => STASH_COMMAND,
            Self::NotAPatch | Self::NotAMailbox | Self::TooLarge(_) | Self::Refused(_) => {
                CHECK_COMMAND
            }
            Self::Selection(_) => "git diff --unified=<context> <base> <target> -- <path>",
        }
    }

    /// The failure as the sentence a notice shows, the same text [`Display`]
    /// prints.
    pub fn message(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for PatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAPatch => {
                write!(
                    formatter,
                    "The input holds no diff, so there is nothing to apply"
                )
            }
            Self::NotAMailbox => write!(
                formatter,
                "The patch is a diff and not a mailbox of commits, so there is no commit to \
                 create from it"
            ),
            Self::NothingToExport => {
                write!(formatter, "Nothing differs, so there is no patch to export")
            }
            Self::TooLarge(len) => write!(
                formatter,
                "The patch is {len} bytes, more than the {MAX_PATCH_IO_BYTES} this client moves at \
                 once"
            ),
            Self::Truncated => write!(
                formatter,
                "The patch is larger than this client reads, so exporting it would lose lines; \
                 nothing was exported"
            ),
            Self::NotAncestor(reason) => write!(formatter, "{reason}"),
            Self::Refused(stderr) => write!(formatter, "git apply refused the patch: {stderr}"),
            Self::Aborted(stderr) => write!(
                formatter,
                "git am stopped and was aborted, so the repository is as it was: {stderr}"
            ),
            Self::Selection(error) => write!(formatter, "{error}"),
            Self::Stash(error) => write!(formatter, "{error}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for PatchError {}

impl From<GitFailure> for PatchError {
    /// A Git that could not be run at all, or that refused a read, is reported
    /// as what it said.
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// The `HEAD` of the worktree at `root`, `None` while the branch is unborn.
fn head(root: &Path) -> Result<Option<CommitHash>, PatchError> {
    optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?
        .map(|oid| full_oid("git rev-parse --verify --quiet HEAD", &oid))
        .transpose()
        .map_err(PatchError::from)
}

/// What the index and the working tree hold beyond `base`, as Git prints it,
/// with every binary change in it.
fn tracked_diff(root: &Path, base: Option<&CommitHash>) -> Result<Vec<u8>, PatchError> {
    let mut args = vec![
        OsString::from("diff"),
        // A binary file without this is a line saying it differs, which applies
        // nowhere.
        OsString::from("--binary"),
        // Repository configuration names programs Git would otherwise run.
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        // `diff.noprefix` and `diff.mnemonicPrefix` would move the paths the
        // patch is read by.
        OsString::from("--src-prefix=a/"),
        OsString::from("--dst-prefix=b/"),
        OsString::from("--no-color"),
    ];
    match base {
        Some(base) => args.push(OsString::from(&base.0)),
        // Before the first commit the index is compared with an empty tree.
        None => args.push(empty_tree(root)?),
    }
    // Everything after `--` is a path, and there is none: the whole tree.
    args.push(OsString::from("--"));
    Ok(run_git(root, args, &[0], &[])?.stdout)
}

/// Every untracked file the status lists, in Git's order.
fn untracked_paths(root: &Path) -> Result<Vec<GitPath>, PatchError> {
    let output = run_git(
        root,
        ["ls-files", "--others", "--exclude-standard", "-z"],
        &[0],
        &[],
    )?;
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(GitPath::from_bytes)
        .collect())
}

/// One untracked file as the patch that creates it.
fn untracked_addition(root: &Path, path: &GitPath) -> Result<Vec<u8>, PatchError> {
    let text = untracked_patch(root, path, MAX_PATCH_IO_BYTES)?;
    if text.truncated {
        return Err(PatchError::Truncated);
    }
    if (!plain_name(path) || text.binary || text.text.contains(NOT_UTF8_REPLACEMENT))
        && let Some(bytes) = no_index_patch(root, path)?
    {
        return Ok(bytes);
    }
    Ok(text.text.into_bytes())
}

/// Whether Git prints a name as it is, so that a header written from decoded
/// text names the same file: no space or TAB (which Git ends such a header
/// with), no quote or back slash (which make it C-quoted) and no byte outside
/// printable ASCII.
fn plain_name(path: &GitPath) -> bool {
    path.as_bytes()
        .iter()
        .all(|byte| (0x21..=0x7e).contains(byte) && *byte != b'"' && *byte != b'\\')
}

/// Git's own diff of an untracked file against nothing, which keeps every byte
/// of it and prints a `GIT binary patch` for binary content. `None` when Git
/// printed nothing at all.
fn no_index_patch(root: &Path, path: &GitPath) -> Result<Option<Vec<u8>>, PatchError> {
    let shown =
        "git diff --binary --no-color --no-ext-diff --no-textconv --no-index /dev/null <path>";
    // This diff takes its two paths as positions, and `--` is not accepted in
    // front of them, so a name that starts with a dash would be read as an
    // option; it is refused here rather than passed on.
    if path.as_bytes().first() == Some(&b'-') {
        return Err(PatchError::Git(GitFailure::new(
            shown,
            format!(
                "{path} starts with a dash, which Git would read as an option; its bytes cannot be \
                 exported"
            ),
        )));
    }
    let output = run_git(
        root,
        [
            OsString::from("diff"),
            OsString::from("--binary"),
            OsString::from("--no-color"),
            OsString::from("--no-ext-diff"),
            OsString::from("--no-textconv"),
            OsString::from("--src-prefix=a/"),
            OsString::from("--dst-prefix=b/"),
            // Exit 1 is what this diff returns for any difference, an empty
            // file included.
            OsString::from("--no-index"),
            OsString::from("/dev/null"),
            path.to_os_string(),
        ],
        &[0, 1],
        &[],
    )?;
    Ok((!output.stdout.is_empty()).then_some(output.stdout))
}

/// [`exported`] of what Git printed: refused when there is no diff in it.
fn exported(bytes: Vec<u8>) -> Result<Exported, PatchError> {
    let parsed = parse(&bytes);
    if !parsed.diff {
        return Err(PatchError::NotAPatch);
    }
    Ok(Exported {
        bytes,
        paths: parsed.paths,
        commits: parsed.commits,
    })
}

/// Refuses an id that is not a full object id before it reaches Git.
fn require_full(oid: &CommitHash) -> Result<(), PatchError> {
    if is_full_oid(&oid.0) {
        return Ok(());
    }
    Err(PatchError::Git(GitFailure::new(
        FORMAT_COMMAND,
        format!(
            "Expected a full 40 or 64 digit commit id, got {:?}; no Git command was run",
            oid.0
        ),
    )))
}

/// `git am` on the patch, with the abort that makes a failure leave the
/// repository as it was; the commits it created, oldest first.
fn am(root: &Path, patch: &[u8]) -> Result<Vec<CommitHash>, PatchError> {
    let before = head(root)?;
    // `git am` exits 1 or 128 when it stops, and stdout then names the patch
    // it stopped at; the status is decided here so both streams are kept.
    let stopped = match run_git(root, ["am", "--whitespace=nowarn"], &[0, 1, 128], patch) {
        Ok(output) if output.status.code() == Some(0) => None,
        Ok(output) => Some(stopped_reason(&output)),
        Err(failure) => Some(failure.stderr),
    };
    if let Some(reason) = stopped {
        // The session directory exists even when `git am` refused to start, and
        // there may be nothing to abort; either way the next command is what
        // matters, and its failure is not reported.
        let _ = run_git(root, ["am", "--abort"], &[0], &[]);
        let after = head(root)?;
        if after != before {
            let [now, was] = [
                after.as_ref().map(|head| &head.0),
                before.as_ref().map(|head| &head.0),
            ];
            return Err(PatchError::Git(GitFailure::new(
                "git am --abort",
                format!(
                    "HEAD is at {} after the abort, not at {}; the repository is not as it was",
                    now.map(String::as_str).unwrap_or("an unborn branch"),
                    was.map(String::as_str).unwrap_or("an unborn branch")
                ),
            )));
        }
        return Err(PatchError::Aborted(reason));
    }
    created(root, before)
}

/// Why `git am` stopped, from both of its streams. The `hint:` lines are left
/// out: they tell the user to continue or skip a session that no longer exists.
fn stopped_reason(output: &std::process::Output) -> String {
    lossy(&output.stdout)
        .lines()
        .chain(lossy(&output.stderr).lines())
        .filter(|line| !line.trim().is_empty() && !line.starts_with("hint:"))
        .map(String::from)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The commits `HEAD` moved past since `before`: `before..HEAD`, or all of
/// `HEAD` when the branch was unborn.
fn created(root: &Path, before: Option<CommitHash>) -> Result<Vec<CommitHash>, PatchError> {
    let shown = "git rev-list --reverse <before>..HEAD";
    let range = match &before {
        Some(before) => format!("{}..HEAD", before.0),
        None => String::from("HEAD"),
    };
    let output = run_git(root, ["rev-list", "--reverse", &range], &[0], &[])?;
    let commits = lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| full_oid(shown, line.trim()))
        .collect::<Result<Vec<_>, _>>()?;
    if commits.is_empty() {
        return Err(PatchError::Git(GitFailure::new(
            shown,
            "git am created no commit",
        )));
    }
    Ok(commits)
}

/// What a patch holds, read off its bytes.
#[derive(Default)]
struct Parsed {
    /// A `diff --git` line was seen, which is what makes the input a patch.
    diff: bool,
    paths: Vec<PatchPath>,
    additions: u32,
    deletions: u32,
    commits: usize,
    subjects: Vec<String>,
    binary: bool,
}

impl Parsed {
    /// Notes a path the first time it appears; a mailbox that changes one file
    /// in several commits still touches it once.
    fn push(&mut self, path: PatchPath) {
        if !self.paths.iter().any(|known| known.path == path.path) {
            self.paths.push(path);
        }
    }
}

/// The header of one file's patch while it is read.
#[derive(Default)]
struct Entry {
    /// The two names of the `diff --git` line, for a header that prints no
    /// `---`/`+++` pair: a mode change, an empty new file, a pure rename.
    names: Option<(GitPath, GitPath)>,
    /// The name of the `--- a/…` line; `None` for `/dev/null`.
    old: Option<GitPath>,
    /// The name of the `+++ b/…` line; `None` for `/dev/null`.
    new: Option<GitPath>,
    created: bool,
    deleted: bool,
    renamed: Option<GitPath>,
    copied: Option<GitPath>,
}

impl Entry {
    /// One line of the header, before the file's first hunk.
    fn header(&mut self, line: &[u8]) {
        if let Some(path) = named(line, b"--- ") {
            self.old = Some(GitPath::from(
                path.strip_prefix("a/").unwrap_or(path.as_str()),
            ));
        } else if let Some(path) = named(line, b"+++ ") {
            self.new = Some(GitPath::from(
                path.strip_prefix("b/").unwrap_or(path.as_str()),
            ));
        } else if line.starts_with(b"new file mode ") {
            self.created = true;
        } else if line.starts_with(b"deleted file mode ") {
            self.deleted = true;
        } else if let Some(path) = named(line, b"rename to ") {
            self.renamed = Some(GitPath::from(path));
        } else if let Some(path) = named(line, b"copy to ") {
            self.copied = Some(GitPath::from(path));
        }
    }

    /// The path and the status the header adds up to.
    fn finish(self) -> Option<PatchPath> {
        let Entry {
            names,
            old,
            new,
            created,
            deleted,
            renamed,
            copied,
        } = self;
        let status = if renamed.is_some() {
            PatchStatus::Renamed
        } else if copied.is_some() {
            PatchStatus::Copied
        } else if created || (old.is_none() && new.is_some()) {
            PatchStatus::Added
        } else if deleted || (new.is_none() && old.is_some()) {
            PatchStatus::Deleted
        } else {
            PatchStatus::Modified
        };
        let path = renamed
            .or(copied)
            .or(new)
            .or(old)
            .or(names.map(|(_, new)| new))?;
        Some(PatchPath { path, status })
    }
}

/// What a line inside a hunk does.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Body {
    Context,
    Deletion,
    Addition,
    /// `\ No newline at end of file`, which is on neither side.
    Marker,
}

/// Reads a patch line by line, as bytes.
fn parse(patch: &[u8]) -> Parsed {
    let mut parsed = Parsed::default();
    let mut entry: Option<Entry> = None;
    // Whether the line being read is inside the header block of a mailbox
    // entry, which ends at its first empty line.
    let mut mail_headers = false;
    // Whether the lines after a `GIT binary patch` are its payload, which no
    // header can be read out of.
    let mut payload = false;
    let mut in_hunk = false;
    let (mut old_left, mut new_left) = (0usize, 0usize);
    for raw in split_lines(patch) {
        let line = strip_cr(raw);
        if in_hunk {
            let (old, new) = (old_left, new_left);
            match body(line) {
                Some(Body::Marker) => continue,
                Some(Body::Context) if old > 0 && new > 0 => {
                    old_left = old - 1;
                    new_left = new - 1;
                }
                Some(Body::Deletion) if old > 0 => {
                    old_left = old - 1;
                    parsed.deletions += 1;
                }
                Some(Body::Addition) if new > 0 => {
                    new_left = new - 1;
                    parsed.additions += 1;
                }
                // No line this hunk expects any more, which is how Git's own
                // parser ends it too; the line is read as what follows a hunk.
                _ => in_hunk = false,
            }
            if in_hunk {
                in_hunk = old_left > 0 || new_left > 0;
                continue;
            }
        }
        if payload {
            if line.starts_with(b"diff --git ") || mailbox_commit(line) {
                payload = false;
            } else {
                continue;
            }
        }
        if mailbox_commit(line) {
            parsed.commits += 1;
            mail_headers = true;
            finish(&mut parsed, entry.take());
            continue;
        }
        if mail_headers {
            if line.is_empty() {
                mail_headers = false;
            } else if let Some(subject) = line.strip_prefix(b"Subject: ") {
                parsed.subjects.push(subject_of(subject));
            }
            continue;
        }
        if line.starts_with(b"diff --git ") {
            finish(&mut parsed, entry.take());
            entry = Some(Entry {
                names: diff_git_names(&line[b"diff --git ".len()..]),
                ..Entry::default()
            });
            parsed.diff = true;
            continue;
        }
        if line.starts_with(b"@@ ") {
            finish(&mut parsed, entry.take());
            (old_left, new_left) = hunk_counts(line).unwrap_or((0, 0));
            in_hunk = true;
            continue;
        }
        if line.starts_with(b"GIT binary patch") || line.starts_with(b"Binary files ") {
            parsed.binary = true;
            finish(&mut parsed, entry.take());
            // Only a `GIT binary patch` has payload behind it; the base85
            // lines hold no space, so none of them reads as a header either.
            payload = line.starts_with(b"GIT binary patch");
            continue;
        }
        if let Some(entry) = entry.as_mut() {
            entry.header(line);
        }
    }
    finish(&mut parsed, entry.take());
    parsed
}

/// Adds the path of a finished file header to `parsed`.
fn finish(parsed: &mut Parsed, entry: Option<Entry>) {
    if let Some(path) = entry.and_then(Entry::finish) {
        parsed.push(path);
    }
}

/// Whether a line opens a commit of a mailbox: `From <oid> Mon Sep 17 …`.
fn mailbox_commit(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"From ") else {
        return false;
    };
    let Some(end) = rest.iter().position(|byte| *byte == b' ') else {
        return false;
    };
    is_full_oid(&lossy(&rest[..end]))
}

/// The subject of a mailbox entry without the `[PATCH]` or `[PATCH n/m]` Git
/// puts in front of it.
fn subject_of(raw: &[u8]) -> String {
    let text = lossy(raw);
    let stripped = text
        .strip_prefix("[PATCH")
        .filter(|rest| rest.starts_with(']') || rest.starts_with(' '))
        .and_then(|rest| rest.split_once(']').map(|(_, after)| after));
    stripped.unwrap_or(&text).trim().to_string()
}

/// The path a `--- `, `+++ `, `rename to ` or `copy to ` line names: anything
/// from a TAB on is dropped (Git appends one to a name with a space in it),
/// a C-quoted name is decoded, and `/dev/null` is no path at all.
fn named(line: &[u8], prefix: &[u8]) -> Option<String> {
    let rest = line.strip_prefix(prefix)?;
    let rest = rest.split(|byte| *byte == b'\t').next()?;
    if rest.is_empty() || rest == b"/dev/null" {
        return None;
    }
    Some(unquote_path(&lossy(rest)))
}

/// The two names of a `diff --git` line, quoted or not, without their `a/` and
/// `b/`. A name with a space in it is quoted, so the two are split at the
/// `" "` between them; otherwise at the ` b/` that ends the first.
fn diff_git_names(rest: &[u8]) -> Option<(GitPath, GitPath)> {
    let text = lossy(rest);
    let (old, new) = match text.split_once("\" \"") {
        Some((old, new)) => (
            unquote_path(&format!("{old}\"")),
            unquote_path(&format!("\"{new}")),
        ),
        None => {
            let split = text.rfind(" b/")?;
            (
                unquote_path(&text[..split]),
                unquote_path(&text[split + 1..]),
            )
        }
    };
    Some((strip_a(old), strip_b(new)))
}

fn strip_a(path: String) -> GitPath {
    GitPath::from(path.strip_prefix("a/").unwrap_or(&path))
}

fn strip_b(path: String) -> GitPath {
    GitPath::from(path.strip_prefix("b/").unwrap_or(&path))
}

/// What a line inside a hunk does; `None` for a line no hunk holds. An empty
/// line is an empty context line, the way Git reads one.
fn body(line: &[u8]) -> Option<Body> {
    match line.first() {
        None => Some(Body::Context),
        Some(b' ') => Some(Body::Context),
        Some(b'-') => Some(Body::Deletion),
        Some(b'+') => Some(Body::Addition),
        Some(b'\\') => Some(Body::Marker),
        _ => None,
    }
}

/// How many lines a `@@ -a[,b] +c[,d] @@` header gives the old and the new
/// side; a count it leaves out is one.
fn hunk_counts(line: &[u8]) -> Option<(usize, usize)> {
    let mut fields = line.split(|byte| byte.is_ascii_whitespace());
    fields.next()?;
    let old = count(fields.next()?, b'-')?;
    let new = count(fields.next()?, b'+')?;
    Some((old, new))
}

fn count(token: &[u8], marker: u8) -> Option<usize> {
    let token = std::str::from_utf8(token.strip_prefix(&[marker])?).ok()?;
    let (_, count) = token.split_once(',').unwrap_or((token, "1"));
    count.parse().ok()
}

/// The lines of a patch, as bytes, with the empty piece a trailing newline
/// leaves behind dropped.
fn split_lines(patch: &[u8]) -> Vec<&[u8]> {
    let mut lines: Vec<&[u8]> = patch.split(|byte| *byte == b'\n').collect();
    if lines.last() == Some(&&[][..]) {
        lines.pop();
    }
    lines
}

/// A line without the `\r` a CRLF patch ends its lines with, which is not part
/// of what a header says.
fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}
