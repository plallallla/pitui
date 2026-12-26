//! The commit boundary of the desktop client: [`commit`] runs `git commit` for
//! a message the user finished, and [`commit_context`] gathers what the editor
//! shows and refuses on before that — the commit an amend would replace and
//! whether it is already published, what the index holds, whether a merge left
//! conflicts, what the configuration says about signing, and whether Git knows
//! who is committing.
//!
//! The message reaches Git on stdin (`-F -`), never as an argument, so a
//! message of any length and any characters arrives unchanged and one that
//! starts with `-` can never be read as an option. `--cleanup=strip` drops the
//! `#` lines a template leaves behind, which is what an edit in Git's own
//! editor would do as well. Hooks always run — nothing here passes
//! `--no-verify` — so a repository that refuses a commit through its
//! `pre-commit` hook refuses it here too, and a commit Git signs is signed by
//! Git, with the failure that brings when no key is usable.
//!
//! Two refusals come before Git does: a message that says nothing once its `#`
//! lines are dropped, and a missing committer identity. Git reports both, but
//! only after the `pre-commit` hook ran, and a hook may format, test or upload
//! for a commit that was never going to exist.
//!
//! A failed commit keeps the draft. `COMMIT_EDITMSG`, the file Git stages the
//! message of the commit in progress in, is read before the commit and again
//! after it failed: a `prepare-commit-msg` or `commit-msg` hook that rewrote the
//! message is handed back as [`CommitFailure::draft`], while the message a
//! previous commit left in that same file is never mistaken for one.

use std::{
    ffi::{OsStr, OsString},
    fmt, fs,
    path::Path,
    path::PathBuf,
    process::Output,
    time::SystemTime,
};

use pitui_core::CommitHash;

use crate::{GitFailure, display_command, sanitize_log_text};

use super::{
    full_oid, line, lossy, optional, path_from_bytes, run, run_git, strip_newline,
    writes::{StatusOptions, UntrackedMode, status_with},
};

/// Cap on text Git or a hook produced and on a message read back from a commit:
/// long enough for a real message, short enough for a notice.
const MAX_TEXT_CHARS: usize = 4000;

/// Cap on a person, as history lists them.
const MAX_PERSON_CHARS: usize = 400;

/// How many past messages the editor offers to reuse.
const RECENT_MESSAGES: usize = 20;

/// How many commits are read to collect the people the editor offers. Author
/// and committer of each are counted, so somebody who applies other people's
/// patches is listed too.
const RECENT_AUTHOR_COMMITS: usize = 200;

/// How many people the editor offers.
const MAX_RECENT_AUTHORS: usize = 30;

/// What `git commit` is asked to do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommitRequest {
    /// The whole message as the user wrote it, `#` lines included; Git strips
    /// those.
    pub message: String,
    /// Replace `HEAD` with a new commit instead of adding one on top of it.
    pub amend: bool,
    /// Append a `Signed-off-by:` line for the committer. Git adds it once, also
    /// when the message already ends with that exact line.
    pub signoff: bool,
}

/// Why a commit is refused before Git runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitBlock {
    /// No line of the message is left once its `#` lines are dropped.
    EmptyMessage,
    /// Git cannot tell who is committing here. The text is Git's own
    /// explanation of what is missing, sanitized and bounded.
    IdentityMissing(String),
}

impl fmt::Display for CommitBlock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyMessage => write!(
                formatter,
                "The commit message says nothing once its `#` lines are dropped; no commit was attempted"
            ),
            Self::IdentityMissing(text) => write!(
                formatter,
                "Git does not know who is committing here; no commit was attempted. {text}"
            ),
        }
    }
}

/// The commit an amend would replace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitHead {
    pub oid: CommitHash,
    /// The first paragraph of the message, folded into one line as Git shows it.
    pub subject: String,
    /// The whole message.
    pub message: String,
    /// How many parents the commit has; a merge has more than one.
    pub parents: usize,
}

/// What the configuration of the repository says about signing commits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SigningConfig {
    /// `commit.gpgsign` is set: Git signs the commit it creates, and fails when
    /// no key is usable.
    pub enabled: bool,
    /// `gpg.format`, when the repository names one; `None` means Git's default.
    pub format: Option<String>,
    /// `user.signingkey` is set, so signing has a key to try.
    pub key_configured: bool,
}

/// Everything the commit editor shows or refuses on, read before the user asks
/// for the commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitContext {
    /// The commit an amend would replace; `None` while the branch is unborn.
    pub head: Option<CommitHead>,
    pub signing: SigningConfig,
    /// The content of the file `commit.template` names, when one is configured
    /// and readable.
    pub template: Option<String>,
    /// The message Git prepared for the commit after `git merge --squash`: the
    /// `SQUASH_MSG` file of the git-dir, its `#` lines included, which the
    /// commit's cleanup drops. The editor offers it as the starting message, as
    /// `git commit` would; `None` when no squash is waiting.
    pub squash_message: Option<String>,
    /// Git's own explanation of the missing committer identity, when
    /// `git var GIT_COMMITTER_IDENT` fails.
    pub identity_missing: Option<String>,
    /// `HEAD` is reachable from a remote-tracking ref, so amending it rewrites
    /// a commit that may already be on a remote. `false` on an unborn branch.
    pub amend_published: bool,
    /// Paths the index differs in from `HEAD`: the truth about what a commit
    /// would contain, whatever the client filters out of its lists.
    pub staged_paths: usize,
    /// Paths a merge left conflicted; Git refuses to commit while there are any.
    pub unmerged_paths: usize,
    /// The messages of the last commits, newest first, for the editor to offer.
    pub recent_messages: Vec<String>,
    /// Distinct authors and committers of the recent history, the most frequent
    /// first, for the editor to offer as co-authors.
    pub recent_authors: Vec<String>,
}

/// What [`commit`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitReport {
    /// The commit that is `HEAD` now.
    pub oid: CommitHash,
    /// The subject of the new commit as Git stored it, after the cleanup.
    pub subject: String,
    /// Parents of the new commit; `0` for the first commit of a repository.
    pub parent_count: usize,
    /// Paths the commit changed against its first parent, or against an empty
    /// tree for a first commit.
    pub files_changed: usize,
    /// The commit an amend replaced; `None` for a commit on top of `HEAD`.
    pub amended: Option<CommitHash>,
    /// What Git and its hooks printed while the commit succeeded, empty when
    /// nothing did. `--quiet` keeps Git's own summary out of it.
    pub output: String,
}

/// A commit Git refused, with the draft it may have rewritten.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitFailure {
    /// The command that ran, as it would be typed.
    pub command: String,
    /// What Git and its hooks printed, sanitized and bounded, with its lines as
    /// they came: a hook's reason is the part the user needs.
    pub message: String,
    /// The message a `prepare-commit-msg` or `commit-msg` hook left behind,
    /// which is not the message that was sent. `None` when no hook touched it,
    /// so the client keeps the draft it already has.
    pub draft: Option<String>,
}

impl fmt::Display for CommitFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.command, self.message)
    }
}

/// How [`commit`] did not commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitError {
    /// Refused before Git ran anything.
    Block(CommitBlock),
    /// Git ran and refused; the draft is whatever the message file holds now.
    Git(CommitFailure),
}

impl fmt::Display for CommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Block(block) => write!(formatter, "{block}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for CommitError {}

impl From<GitFailure> for CommitError {
    /// A Git that could not be run at all, or that could not report an exit
    /// status, is one failure among the others: the client shows the reason and
    /// keeps the draft either way.
    fn from(failure: GitFailure) -> Self {
        Self::Git(CommitFailure {
            command: failure.command,
            message: sanitize_log_text(&failure.stderr, MAX_TEXT_CHARS),
            draft: None,
        })
    }
}

/// Gathers what the commit editor shows and refuses on, from the repository at
/// `root`.
///
/// Nothing here changes the repository, and a repository that cannot answer one
/// of these questions is a failure rather than a half-filled context: the editor
/// would otherwise offer to commit with a warning missing.
pub fn commit_context(root: &Path) -> Result<CommitContext, GitFailure> {
    let head = read_head(root)?;
    let amend_published = match &head {
        Some(head) => published(root, &head.oid)?,
        None => false,
    };
    let has_head = head.is_some();
    Ok(CommitContext {
        signing: signing_config(root)?,
        template: commit_template(root)?,
        squash_message: squash_message(root)?,
        identity_missing: missing_identity(root)?,
        staged_paths: staged_paths(root)?,
        unmerged_paths: unmerged_paths(root)?,
        recent_messages: recent_messages(root, has_head)?,
        recent_authors: recent_authors(root, has_head)?,
        amend_published,
        head,
    })
}

/// Commits the index of the worktree at `root` with the message of `request`.
///
/// The message goes to Git's stdin and the repository's hooks run as the user
/// configured them; nothing here skips a hook. An empty message and a missing
/// committer identity are refused first, because Git would only report them
/// after the `pre-commit` hook had run. Everything Git refuses is reported with
/// the command that ran and what Git and its hooks said, and the message a hook
/// rewrote comes back with it.
pub fn commit(root: &Path, request: &CommitRequest) -> Result<CommitReport, CommitError> {
    if !says_anything(&request.message) {
        return Err(CommitError::Block(CommitBlock::EmptyMessage));
    }
    let identity = any_exit_code(root, ["var", "GIT_COMMITTER_IDENT"], &[])?;
    if !identity.status.success() {
        return Err(CommitError::Block(CommitBlock::IdentityMissing(
            sanitize_log_text(&spoken(&identity), MAX_TEXT_CHARS),
        )));
    }
    let amended = amended_head(root, request)?;
    let editmsg = edit_message_file(root)?;
    let args = commit_args(request);
    let shown = display_command(&args);
    // A failure here means Git reported no exit status at all, for example
    // because a hook killed it; the message file may still hold a new draft.
    let output = match any_exit_code(root, &args, request.message.as_bytes()) {
        Ok(output) => output,
        Err(failure) => {
            return Err(CommitError::Git(CommitFailure {
                command: failure.command,
                message: sanitize_log_text(&failure.stderr, MAX_TEXT_CHARS),
                draft: hook_draft(editmsg.as_ref(), &request.message),
            }));
        }
    };
    let output_text = sanitize_log_text(&spoken(&output), MAX_TEXT_CHARS);
    if !output.status.success() {
        return Err(CommitError::Git(CommitFailure {
            command: shown,
            message: output_text,
            draft: hook_draft(editmsg.as_ref(), &request.message),
        }));
    }
    let described = describe(root, &head_oid(root)?)?;
    Ok(CommitReport {
        files_changed: changed_files(root, described.first_parent.as_ref(), &described.oid)?,
        subject: described.subject,
        parent_count: described.parent_count,
        amended,
        output: output_text,
        oid: described.oid,
    })
}

/// The full id of the commit just made: `HEAD` after the commit, which is where
/// `git commit` puts it. `--quiet` makes Git say nothing about the commit it
/// created, so the ref is the only answer there is.
fn head_oid(root: &Path) -> Result<CommitHash, GitFailure> {
    full_oid(
        "git rev-parse --verify HEAD",
        &line(&run(root, ["rev-parse", "--verify", "HEAD"])?.stdout),
    )
}

/// The arguments of the commit itself. The message is not among them: it is
/// written to Git's stdin. `--quiet` keeps Git's own summary out of the output
/// read back for a notice, and `--cleanup=strip` drops the `#` lines a template
/// or a leftover draft left in the message, exactly as an edit in Git's own
/// editor would.
fn commit_args(request: &CommitRequest) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("commit"),
        OsString::from("--quiet"),
        OsString::from("--cleanup=strip"),
        OsString::from("-F"),
        OsString::from("-"),
    ];
    if request.amend {
        args.push(OsString::from("--amend"));
    }
    if request.signoff {
        args.push(OsString::from("--signoff"));
    }
    args
}

/// The commit an amend replaces, read before Git runs. `None` unless an amend
/// was asked for, and also while `HEAD` is unborn: Git then refuses the amend
/// itself, in its own words.
fn amended_head(root: &Path, request: &CommitRequest) -> Result<Option<CommitHash>, CommitError> {
    if !request.amend {
        return Ok(None);
    }
    let shown = "git rev-parse --verify --quiet HEAD";
    let head = optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?;
    Ok(head.map(|oid| full_oid(shown, &oid)).transpose()?)
}

/// Whether any line of `message` survives the cleanup: not blank and not
/// starting with `#`. Judged on the message as it was written, because Git
/// aborts a commit whose message cleanup leaves nothing — after its hooks ran.
fn says_anything(message: &str) -> bool {
    message.lines().any(|line| {
        let line = line.trim_start();
        !line.is_empty() && !line.starts_with('#')
    })
}

/// The file Git stages the message of the commit in progress in, and what it
/// held before the commit ran.
struct EditMsg {
    path: PathBuf,
    /// Modification time and content before the commit, `None` when there was
    /// no such file yet.
    before: Option<(SystemTime, Vec<u8>)>,
}

/// Where `COMMIT_EDITMSG` is, resolved before the commit runs so the file can
/// be compared with itself afterwards; what it held is kept beside it. Nothing
/// here is worth failing a commit over, so an unresolvable path simply means
/// there is no draft.
fn edit_message_file(root: &Path) -> Result<Option<EditMsg>, GitFailure> {
    let Some(path) = git_dir_file(root, "COMMIT_EDITMSG")? else {
        return Ok(None);
    };
    let before = fs::metadata(&path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .zip(fs::read(&path).ok());
    Ok(Some(EditMsg { before, path }))
}

/// Where the file `name` of the git-dir lies (`--git-path`), when Git names it
/// and it lies inside the git-dir of this worktree.
///
/// The file is read only there, so no configuration can make this boundary read
/// a file of somebody else's choosing. Both paths are canonicalized for that
/// comparison: the worktree root the caller passed may contain a symlink, in
/// which case the two spellings would not share a prefix. Nothing here is worth
/// failing a commit over, so an unresolvable path simply means there is no file.
fn git_dir_file(root: &Path, name: &str) -> Result<Option<PathBuf>, GitFailure> {
    let file = run(root, ["rev-parse", "--git-path", name])?;
    let file = path_from_bytes(strip_newline(&file.stdout));
    let file = if file.is_absolute() {
        file
    } else {
        root.join(file)
    };
    let dir = run(root, ["rev-parse", "--absolute-git-dir"])?;
    let dir = path_from_bytes(strip_newline(&dir.stdout));
    let Some(name) = file.file_name() else {
        return Ok(None);
    };
    // The directory is what can be canonicalized before the file exists.
    let Some(parent) = file.parent() else {
        return Ok(None);
    };
    let (Ok(parent), Ok(dir)) = (fs::canonicalize(parent), fs::canonicalize(dir)) else {
        return Ok(None);
    };
    if !parent.starts_with(&dir) {
        return Ok(None);
    }
    Ok(Some(parent.join(name)))
}

/// The message Git prepared after `git merge --squash`, from the `SQUASH_MSG`
/// file of the git-dir, which Git removes once the commit is made. It is
/// offered as the starting message, `#` lines included, as `git commit` opens
/// it; a file that is not there, cannot be read or lies outside the git-dir
/// simply means no squash is waiting.
fn squash_message(root: &Path) -> Result<Option<String>, GitFailure> {
    let Some(file) = git_dir_file(root, "SQUASH_MSG")? else {
        return Ok(None);
    };
    let Ok(bytes) = fs::read(file) else {
        return Ok(None);
    };
    Ok(Some(sanitize_log_text(
        &String::from_utf8_lossy(&bytes),
        MAX_TEXT_CHARS,
    )))
}

/// The message a hook left in the message file, when it is one.
///
/// The file counts as rewritten only when its content changed while the commit
/// ran and no longer equals the message that was sent: Git writes the sent
/// message there before any hook sees it, and a `pre-commit` that rejects leaves
/// whatever an earlier commit wrote. Comparing with the file as it was before —
/// its modification time as well as its content, so a hook that writes the same
/// bytes an earlier commit left is still heard — keeps that older message from
/// being offered back as a draft.
fn hook_draft(editmsg: Option<&EditMsg>, sent: &str) -> Option<String> {
    let editmsg = editmsg?;
    let bytes = fs::read(&editmsg.path).ok()?;
    let modified = fs::metadata(&editmsg.path).ok()?.modified().ok();
    let untouched = editmsg
        .before
        .as_ref()
        .is_some_and(|(time, before)| Some(*time) == modified && before.as_slice() == bytes);
    if untouched {
        return None;
    }
    // Only the newline that ends the file is dropped; the hook's own lines and
    // comments are the draft, as written.
    let text = String::from_utf8_lossy(&bytes).trim_end().to_string();
    (text != sent.trim_end()).then(|| sanitize_log_text(&text, MAX_TEXT_CHARS))
}

/// The commit `HEAD` names, or `None` while the branch is unborn.
fn read_head(root: &Path) -> Result<Option<CommitHead>, GitFailure> {
    let shown = "git rev-parse --verify --quiet HEAD";
    let Some(oid) = optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])? else {
        return Ok(None);
    };
    let described = describe(root, &full_oid(shown, &oid)?)?;
    Ok(Some(CommitHead {
        oid: described.oid,
        subject: described.subject,
        message: described.message,
        parents: described.parent_count,
    }))
}

/// One commit as Git describes it: for the commit just made and for the one an
/// amend would replace.
struct Described {
    oid: CommitHash,
    /// Full id of the first parent; `None` for a root commit.
    first_parent: Option<CommitHash>,
    parent_count: usize,
    subject: String,
    message: String,
}

fn describe(root: &Path, oid: &CommitHash) -> Result<Described, GitFailure> {
    let shown = "git show --no-patch --format=format:<parents, subject, message> <commit>";
    let output = run(
        root,
        [
            OsString::from("show"),
            OsString::from("--no-patch"),
            // Notes would be appended to the message, a signature check would
            // be printed above it.
            OsString::from("--no-notes"),
            OsString::from("--no-show-signature"),
            OsString::from("--no-color"),
            // Unlike the bare `--format=`, the `format:` spelling makes Git
            // append no record terminator, so stdout is exactly the record.
            OsString::from("--format=format:%P%x00%s%x00%B"),
            // The `^{commit}` suffix keeps a tag or a tree id from being read as
            // file contents instead of a commit.
            OsString::from(format!("{}^{{commit}}", oid.0)),
        ],
    )?;
    let record = output.stdout;
    let fields: Vec<&[u8]> = record.splitn(3, |byte| *byte == 0).collect();
    let Some([parents, subject, message]) = fields.first_chunk::<3>() else {
        return Err(GitFailure::new(
            shown,
            "Git commit output held fewer fields than expected",
        ));
    };
    let first_parent = parents
        .split(|byte| *byte == b' ')
        .find(|parent| !parent.is_empty())
        .map(|parent| full_oid(shown, &lossy(parent)))
        .transpose()?;
    Ok(Described {
        oid: oid.clone(),
        first_parent,
        parent_count: count_parents(parents),
        subject: sanitize_log_text(&lossy(subject), MAX_TEXT_CHARS),
        // Git adds no record terminator here, so this only drops the newline
        // that ends the commit object's message.
        message: sanitize_log_text(&lossy(strip_newline(message)), MAX_TEXT_CHARS),
    })
}

/// How many paths the commit changed against its first parent, or against an
/// empty tree for a root commit: the size of the commit, whatever a filter in
/// the client hides.
fn changed_files(
    root: &Path,
    first_parent: Option<&CommitHash>,
    oid: &CommitHash,
) -> Result<usize, GitFailure> {
    let mut args = vec![
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("--name-only"),
        OsString::from("--no-commit-id"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from("-z"),
    ];
    match first_parent {
        // Naming both ends diffs a merge commit against the branch it merged
        // into; a single revision would show no diff at all.
        Some(parent) => args.push(OsString::from(parent.0.clone())),
        // `--root` diffs a first commit against the empty tree, in whichever
        // object format the repository uses.
        None => args.push(OsString::from("--root")),
    }
    args.push(OsString::from(oid.0.clone()));
    Ok(count_paths(&run(root, args)?.stdout))
}

/// Whether any remote-tracking ref already contains `oid`: amending it rewrites
/// a commit other people may have.
fn published(root: &Path, oid: &CommitHash) -> Result<bool, GitFailure> {
    let output = run(
        root,
        [
            OsString::from("for-each-ref"),
            OsString::from("--contains"),
            OsString::from(oid.0.clone()),
            OsString::from("refs/remotes"),
        ],
    )?;
    Ok(!output.stdout.is_empty())
}

fn signing_config(root: &Path) -> Result<SigningConfig, GitFailure> {
    Ok(SigningConfig {
        enabled: config_bool(optional(root, ["config", "--get", "commit.gpgsign"])?),
        format: optional(root, ["config", "--get", "gpg.format"])?,
        key_configured: optional(root, ["config", "--get", "user.signingkey"])?.is_some(),
    })
}

/// Reads a Git boolean the way Git does: `true`, `yes` and `on` are on, `false`,
/// `no`, `off` and an empty value are off, and a number is on when it is not
/// zero.
fn config_bool(value: Option<String>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let value = value.trim();
    if let Ok(number) = value.parse::<i64>() {
        return number != 0;
    }
    !matches!(
        value.to_ascii_lowercase().as_str(),
        "" | "false" | "no" | "off"
    )
}

/// The text of the file `commit.template` names, the starting point of a new
/// message. A template that cannot be read is no reason to refuse a commit, so
/// it is simply not offered.
fn commit_template(root: &Path) -> Result<Option<String>, GitFailure> {
    let Some(template) = optional(root, ["config", "--get", "commit.template"])? else {
        return Ok(None);
    };
    // Git resolves a relative template against the directory it runs in, which
    // is the worktree root here.
    let file = Path::new(&template);
    let file = if file.is_absolute() {
        file.to_path_buf()
    } else {
        root.join(file)
    };
    let Ok(bytes) = fs::read(file) else {
        return Ok(None);
    };
    Ok(Some(sanitize_log_text(
        &String::from_utf8_lossy(&bytes),
        MAX_TEXT_CHARS,
    )))
}

/// Git's own explanation of the missing committer identity, or `None` when Git
/// knows who is committing. Read before any commit so a missing identity is
/// reported before a hook runs.
fn missing_identity(root: &Path) -> Result<Option<String>, GitFailure> {
    let output = any_exit_code(root, ["var", "GIT_COMMITTER_IDENT"], &[])?;
    Ok((!output.status.success()).then(|| sanitize_log_text(&spoken(&output), MAX_TEXT_CHARS)))
}

/// Paths the index holds that `HEAD` does not, or the other way round. On an
/// unborn branch Git compares the index with an empty tree, so the first commit
/// counts the same way.
fn staged_paths(root: &Path) -> Result<usize, GitFailure> {
    let output = run(
        root,
        [
            OsString::from("diff"),
            OsString::from("--cached"),
            OsString::from("--name-only"),
            OsString::from("-z"),
        ],
    )?;
    Ok(count_paths(&output.stdout))
}

/// Paths a merge left conflicted. Untracked files are not listed: they cannot
/// be unmerged, and walking the worktree for them is the expensive part of a
/// status call.
fn unmerged_paths(root: &Path) -> Result<usize, GitFailure> {
    let status = StatusOptions {
        untracked: UntrackedMode::None,
        ignored: false,
    };
    Ok(status_with(root, &status)?
        .iter()
        .filter(|change| change.is_conflicted())
        .count())
}

/// The messages of the last few commits, newest first, exactly as Git stored
/// them — `#` lines a commit was created with included, because they are part
/// of that message.
fn recent_messages(root: &Path, has_head: bool) -> Result<Vec<String>, GitFailure> {
    if !has_head {
        // `git log` fails on a branch without a commit; there is nothing to
        // offer rather than something missing.
        return Ok(Vec::new());
    }
    let output = run(
        root,
        [
            OsString::from("log"),
            OsString::from(format!("-n{RECENT_MESSAGES}")),
            OsString::from("-z"),
            OsString::from("--no-notes"),
            OsString::from("--no-show-signature"),
            OsString::from("--no-color"),
            // `-z` ends each record with a NUL instead of a newline, so the
            // newlines inside a message are all its own.
            OsString::from("--format=%B"),
        ],
    )?;
    Ok(split_records(&output.stdout)
        .into_iter()
        .map(|message| sanitize_log_text(&lossy(strip_newline(message)), MAX_TEXT_CHARS))
        .collect())
}

/// Distinct authors and committers of the recent history, most frequent first.
fn recent_authors(root: &Path, has_head: bool) -> Result<Vec<String>, GitFailure> {
    if !has_head {
        return Ok(Vec::new());
    }
    let output = run(
        root,
        [
            OsString::from("log"),
            OsString::from(format!("-n{RECENT_AUTHOR_COMMITS}")),
            OsString::from("-z"),
            OsString::from("--no-notes"),
            OsString::from("--no-show-signature"),
            OsString::from("--no-color"),
            // Author and committer of each commit; the NUL between them and the
            // one that ends the record make every field one person.
            OsString::from("--format=%an <%ae>%x00%cn <%ce>"),
        ],
    )?;
    Ok(rank_people(&split_records(&output.stdout)))
}

/// The people of `fields`, the most frequent first and equal counts in the order
/// they first appeared, at most [`MAX_RECENT_AUTHORS`] of them.
fn rank_people(fields: &[&[u8]]) -> Vec<String> {
    let mut counts: Vec<(&[u8], usize)> = Vec::new();
    for field in fields.iter().copied().filter(|field| !field.is_empty()) {
        match counts.iter_mut().find(|(seen, _)| *seen == field) {
            Some((_, count)) => *count += 1,
            None => counts.push((field, 1)),
        }
    }
    // A stable sort keeps the first-appearance order of equal counts.
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    counts.truncate(MAX_RECENT_AUTHORS);
    counts
        .into_iter()
        .map(|(person, _)| sanitize_log_text(&lossy(person), MAX_PERSON_CHARS))
        .collect()
}

/// Records of `-z` output, without the empty tail the last NUL leaves behind.
fn split_records(bytes: &[u8]) -> Vec<&[u8]> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .collect()
}

/// Paths in `-z --name-only` output, which NUL separates.
fn count_paths(bytes: &[u8]) -> usize {
    bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .count()
}

fn count_parents(parents: &[u8]) -> usize {
    parents
        .split(|byte| *byte == b' ')
        .filter(|parent| !parent.is_empty())
        .count()
}

/// What Git wrote to both streams, stdout first: a hook's words on stdout and
/// Git's own on stderr are both part of what the user has to read. The lines are
/// kept as they came, only the edges are trimmed.
fn spoken(output: &Output) -> String {
    combine(&output.stdout, &output.stderr)
}

fn combine(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(stdout).into_owned();
    let stderr = String::from_utf8_lossy(stderr);
    if !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    text.trim().to_string()
}

/// The Git process of this module, with every exit status returned: `git commit`
/// fails through its hooks and through what is or is not staged, and the caller
/// reads the status itself so both streams come back with it.
fn any_exit_code<I, S>(root: &Path, args: I, input: &[u8]) -> Result<Output, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git(root, args, &(0..=255).collect::<Vec<_>>(), input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_says_something_only_through_a_line_git_would_keep() {
        assert!(says_anything("Add a file"));
        assert!(says_anything("\n\n  Add a file  \n\n"));
        // A comment line and blank lines are all cleanup=strip leaves nothing of.
        assert!(!says_anything(""));
        assert!(!says_anything("   \n\t\n"));
        assert!(!says_anything("# Add a file\n# another comment\n"));
        // The subject may be a comment when the body says something.
        assert!(says_anything("# template hint\n\nAdd a file\n"));
    }

    #[test]
    fn commit_args_never_carry_the_message_or_skip_a_hook() {
        let plain = commit_args(&CommitRequest {
            message: "Add a file".into(),
            amend: false,
            signoff: false,
        });
        assert_eq!(
            plain,
            ["commit", "--quiet", "--cleanup=strip", "-F", "-"].map(OsString::from)
        );

        let all = commit_args(&CommitRequest {
            message: "--amend is not an option here".into(),
            amend: true,
            signoff: true,
        });
        assert_eq!(
            all,
            [
                "commit",
                "--quiet",
                "--cleanup=strip",
                "-F",
                "-",
                "--amend",
                "--signoff",
            ]
            .map(OsString::from)
        );
        for argument in &all {
            assert_ne!(argument, "--no-verify");
            assert!(!argument.to_string_lossy().contains("is not an option"));
        }
    }

    #[test]
    fn git_booleans_are_read_the_way_git_reads_them() {
        for value in ["true", "yes", "on", "1", "42", "TRUE", " true "] {
            assert!(config_bool(Some(value.into())), "{value}");
        }
        for value in ["", "false", "no", "off", "0", "00"] {
            assert!(!config_bool(Some(value.into())), "{value}");
        }
        assert!(!config_bool(None));
    }

    #[test]
    fn records_and_paths_split_on_nul_and_skip_the_empty_tail() {
        assert_eq!(
            split_records(b"two\n\0one\n\0"),
            [b"two\n".as_slice(), b"one\n".as_slice()]
        );
        assert!(split_records(b"").is_empty());
        assert_eq!(count_paths(b"a.txt\0sub/b.txt\0"), 2);
        assert_eq!(count_paths(b""), 0);
        assert_eq!(count_parents(b""), 0);
        assert_eq!(count_parents(b"a b"), 2);
    }

    #[test]
    fn people_are_ranked_by_how_often_they_committed_and_otherwise_by_arrival() {
        let fields: [&[u8]; 7] = [
            &b"Ada <ada@example.invalid>"[..],
            b"Committer <c@example.invalid>",
            b"Ada <ada@example.invalid>",
            b"Grace <grace@example.invalid>",
            b"Committer <c@example.invalid>",
            b"Grace <grace@example.invalid>",
            b"",
        ];
        assert_eq!(
            rank_people(&fields),
            [
                "Ada <ada@example.invalid>",
                "Committer <c@example.invalid>",
                "Grace <grace@example.invalid>",
            ]
        );
    }

    #[test]
    fn people_are_capped_so_a_huge_repository_cannot_fill_the_editor() {
        let owned: Vec<Vec<u8>> = (0..40)
            .map(|index| format!("Person {index} <p{index}@example.invalid>").into_bytes())
            .collect();
        let fields: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
        assert_eq!(rank_people(&fields).len(), MAX_RECENT_AUTHORS);
    }

    #[test]
    fn both_streams_are_reported_with_their_lines_intact() {
        assert_eq!(combine(b"", b""), "");
        assert_eq!(
            combine(b"", b"fatal: nothing to commit\n"),
            "fatal: nothing to commit"
        );
        assert_eq!(combine(b"hook spoke\n", b""), "hook spoke");
        // stdout and stderr each keep their own lines.
        assert_eq!(
            combine(b"first\nsecond", b"third\n"),
            "first\nsecond\nthird"
        );
    }
}
