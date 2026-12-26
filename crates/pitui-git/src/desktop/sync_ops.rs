//! Moving commits between this repository and its remote: [`push_plan`] asks
//! Git what a push would do to every ref without doing anything, [`push`]
//! does it under the lease the plan was shown with, [`pull`] integrates the
//! upstream of the current branch — by a merge, a rebase or a fast-forward
//! only — and [`fast_forward`] moves a local branch onto the commit its
//! upstream ref already holds, without touching the network.
//!
//! The boundary is [`super::remote_ops`]'s: Git runs without anything that
//! could prompt, with its output scrubbed and capped, and is killed and waited
//! for when the user cancels or a timeout passes. Nothing here forces a push:
//! a ref Git refuses comes back as [`PushOutcome::Rejected`] with Git's
//! reason, and a push that rewrites history needs a [`Lease`] naming the
//! commit the remote was at when the plan was shown. Git checks the remote
//! against that id and refuses with `stale info` when it moved in the
//! meantime, so the person reviews the new remote state before trying again.
//! The lease is the only way a non-fast-forward goes through, and it is never
//! made here.
//!
//! A rejection is a report, not a failure: [`push`] says for every ref whether
//! it moved, so a push that moved some refs and refused others says so, and an
//! atomic push that moved nothing says why. A failure is what stopped Git
//! before it could report on any ref: no credential, an unknown host key, no
//! connection, a timeout, a cancel, a local hook, or an address naming no
//! repository — classified like a fetch's ([`FailureKind`]).
//!
//! [`pull`] runs `git pull` with the strategy named on its command line, so
//! `pull.rebase`, `pull.ff` and `rebase.autoStash` in the repository's
//! configuration never decide; the upstream is the one the branch has
//! configured, read here first so a detached `HEAD` or a branch without an
//! upstream is refused before Git runs. A pull that stops on a conflict is a
//! report ([`PullOutcome::Conflict`]), not an error: Git left a merge or a
//! rebase in progress, which [`super::ongoing`] sees and the operation strip
//! continues. With `autostash`, what became of the stashed changes is part of
//! the report: Git applies them itself and may leave them in the stash list,
//! and names that in words that differ between its versions, so an index a
//! finished pull left unmerged settles it whatever Git said.
//! [`fast_forward`] reads the relation of the two refs first, so a
//! branch that diverged is refused as such, with the counts, before Git runs.

use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{
    full_oid, is_full_oid, optional,
    ref_ops::{
        RefError, branch_exists, branch_states, check_full_ref, check_name, ref_exists, tag_exists,
    },
    remote_ops::{
        FailureKind, MAX_NOTES, Progress, RemoteError, StreamExit, check_remote_name,
        progress_line, remotes, run_streaming, scrub,
    },
    run_git,
};

const PUSH_COMMAND: &str = "git push [--dry-run] [--atomic] [--follow-tags] [--force-with-lease=<ref>:<oid>] -- <remote> <src>:<dst>…";
const PULL_COMMAND: &str =
    "git pull --progress [--no-rebase --ff | --rebase | --ff-only] [--autostash]";
const COUNT_COMMAND: &str = "git rev-list --left-right --count <branch>...<upstream>";
const HEAD_COMMAND: &str = "git rev-parse --verify --quiet HEAD";

/// How Git says a merge was refused because of what is in the working tree,
/// by the fast-forward of a pull and by a merge alike.
const OVERWRITTEN_BY_MERGE: &str = "would be overwritten by merge";
const STASH_FIRST: &str = "Please commit your changes or stash them";

/// What one push moves.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PushTarget {
    /// The local branch `name`, to the remote branch `to`, or to the remote
    /// branch of the same name.
    Branch { name: String, to: Option<String> },
    /// The tag `name`, to the tag of the same name.
    Tag(String),
    /// Deletes the remote branch or tag `reference` names, a full ref name
    /// such as `refs/heads/old`.
    Delete(String),
}

/// What Git is told the remote ref has to be at for a push that rewrites it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lease {
    /// The ref on the remote, a full name such as `refs/heads/main`.
    pub reference: String,
    /// The commit the remote ref was at when the plan was shown; a remote at
    /// any other commit is refused by Git.
    pub expected: CommitHash,
}

/// How a push runs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PushOptions {
    /// Every ref moves or none does.
    pub atomic: bool,
    /// Annotated tags reachable from the branches pushed go along.
    pub follow_tags: bool,
    /// The refs whose history the push may rewrite, each with the commit the
    /// remote has to be at.
    pub leases: Vec<Lease>,
}

/// What Git did, or says it would do, to one ref of a push.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PushOutcome {
    /// The remote had no such ref.
    New,
    /// The remote ref moved to a descendant.
    FastForward,
    /// The remote ref moved to a commit that does not descend from it, as the
    /// lease allowed.
    Forced,
    Deleted,
    UpToDate,
    /// Git left the remote ref alone: `status` is what it wrote in brackets
    /// (`rejected`, `remote rejected`) and `reason` what it added in
    /// parentheses (`non-fast-forward`, `stale info`, `already exists`,
    /// `atomic push failed`, `pre-receive hook declined`).
    Rejected {
        status: String,
        reason: Option<String>,
    },
}

impl PushOutcome {
    /// Whether the remote ref moved.
    pub fn moved(&self) -> bool {
        matches!(
            self,
            Self::New | Self::FastForward | Self::Forced | Self::Deleted
        )
    }

    /// Whether a lease is what this ref needs: Git refused a non-fast-forward.
    pub fn needs_lease(&self) -> bool {
        matches!(self, Self::Rejected { reason: Some(reason), .. } if reason == "non-fast-forward")
    }
}

/// One ref of a push as Git reported it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PushUpdate {
    /// The full name of the local branch or tag pushed, `None` for a deletion.
    pub source: Option<String>,
    /// The ref on the remote, a full name.
    pub reference: String,
    pub outcome: PushOutcome,
    /// The abbreviated ids of the range Git printed, when it printed one.
    pub from: Option<String>,
    pub to: Option<String>,
}

impl PushUpdate {
    /// The name the person knows the remote ref by: `main`, `feature/x`,
    /// `v1`; anything but a branch or a tag keeps its full name.
    pub fn name(&self) -> &str {
        self.reference
            .strip_prefix("refs/heads/")
            .or_else(|| self.reference.strip_prefix("refs/tags/"))
            .unwrap_or(&self.reference)
    }
}

/// What a push did, or — from [`push_plan`] — what Git says it would do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PushReport {
    /// The remote's name.
    pub remote: String,
    /// The address Git pushed to, without its user info and query.
    pub url: String,
    /// One row per ref, in Git's order.
    pub updates: Vec<PushUpdate>,
    /// Scrubbed lines Git printed besides progress and the per-ref summary:
    /// hints and the remote's own messages, at most [`MAX_NOTES`].
    pub notes: Vec<String>,
}

impl PushReport {
    /// How many refs moved.
    pub fn moved(&self) -> usize {
        self.updates
            .iter()
            .filter(|update| update.outcome.moved())
            .count()
    }

    /// How many refs Git refused.
    pub fn rejected(&self) -> usize {
        self.updates
            .iter()
            .filter(|update| matches!(update.outcome, PushOutcome::Rejected { .. }))
            .count()
    }

    /// Whether some ref needs a lease to go through.
    pub fn needs_lease(&self) -> bool {
        self.updates
            .iter()
            .any(|update| update.outcome.needs_lease())
    }

    /// Whether Git moved some refs and refused others.
    pub fn partial(&self) -> bool {
        self.moved() > 0 && self.rejected() > 0
    }
}

/// Why a push did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PushError {
    /// The remote's name was refused, or no remote has it.
    Remote(RemoteError),
    /// A branch, tag, ref or lease was refused before Git ran.
    Ref(RefError),
    /// Git stopped before it could report on any ref.
    Git(GitFailure),
    Cancelled,
    Timeout,
}

impl PushError {
    /// The kind of a failure, in the terms the activity list shows.
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Git(failure) => FailureKind::classify(&failure.stderr),
            Self::Timeout => FailureKind::Timeout,
            Self::Remote(_) | Self::Ref(_) | Self::Cancelled => FailureKind::Other,
        }
    }
}

impl fmt::Display for PushError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Remote(error) => write!(formatter, "{error}"),
            Self::Ref(error) => write!(formatter, "{error}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Cancelled => write!(formatter, "cancelled"),
            Self::Timeout => write!(formatter, "Git did not finish in time."),
        }
    }
}

impl std::error::Error for PushError {}

impl From<GitFailure> for PushError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

impl From<RemoteError> for PushError {
    fn from(error: RemoteError) -> Self {
        Self::Remote(error)
    }
}

impl From<RefError> for PushError {
    fn from(error: RefError) -> Self {
        Self::Ref(error)
    }
}

/// What a running job reports, in the order Git printed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncEvent {
    Progress(Progress),
    Note(String),
}

/// Asks Git what pushing `targets` to `remote` would do, without doing it.
///
/// Everything is judged first as [`push`] judges it, so a plan exists only for
/// a push that could run. A ref Git would refuse is in the plan as
/// [`PushOutcome::Rejected`]; a lease in `options` is what tells Git a
/// rewritten ref may move, and the plan says whether the remote is still at
/// the commit the lease expects.
pub fn push_plan(
    root: &Path,
    remote: &str,
    targets: &[PushTarget],
    options: &PushOptions,
    cancel: &AtomicBool,
    timeout: Option<Duration>,
) -> Result<PushReport, PushError> {
    let prepared = prepare_push(root, remote, targets, options, true)?;
    run_push(root, prepared, cancel, timeout, &mut |_| {})
}

/// Pushes `targets` to `remote`.
///
/// Names are judged as [`super::ref_ops`] judges them, a remote that is not
/// configured and a branch or tag that does not exist locally are refused
/// before Git runs, and every refspec is built here from full ref names, so
/// nothing the caller holds reaches Git as an option. The remote is contacted
/// with nothing that could prompt; Git is killed and waited for when `cancel`
/// is set or `timeout` has passed. What Git reported per ref is the report
/// even when its exit status says some refs were refused; only a Git that
/// reported nothing is a failure.
pub fn push(
    root: &Path,
    remote: &str,
    targets: &[PushTarget],
    options: &PushOptions,
    cancel: &AtomicBool,
    timeout: Option<Duration>,
    on_event: &mut dyn FnMut(SyncEvent),
) -> Result<PushReport, PushError> {
    let prepared = prepare_push(root, remote, targets, options, false)?;
    run_push(root, prepared, cancel, timeout, on_event)
}

struct PreparedPush {
    args: Vec<OsString>,
    remote: String,
}

fn prepare_push(
    root: &Path,
    remote: &str,
    targets: &[PushTarget],
    options: &PushOptions,
    dry_run: bool,
) -> Result<PreparedPush, PushError> {
    check_remote_name(remote)?;
    if !remotes(root)?.iter().any(|known| known.name == remote) {
        return Err(RemoteError::Missing(remote.to_string()).into());
    }
    if targets.is_empty() {
        return Err(RefError::Invalid {
            name: String::new(),
            reason: "Nothing to push.".to_string(),
        }
        .into());
    }
    let mut args: Vec<OsString> = vec![
        "-c".into(),
        "credential.interactive=never".into(),
        // The report carries Git's hints, and Git prints each of them only
        // when its own advice switch and the push-update switch are both on;
        // a configuration that silences them for the terminal would leave
        // the report without them.
        "-c".into(),
        "advice.pushUpdateRejected=true".into(),
        "-c".into(),
        "advice.pushNonFFCurrent=true".into(),
        "-c".into(),
        "advice.pushFetchFirst=true".into(),
        "-c".into(),
        "advice.pushNeedsForce=true".into(),
        "-c".into(),
        "advice.pushRefNeedsUpdate=true".into(),
        "push".into(),
        "--porcelain".into(),
    ];
    args.push(if dry_run { "--dry-run" } else { "--progress" }.into());
    if options.atomic {
        args.push("--atomic".into());
    }
    if options.follow_tags {
        args.push("--follow-tags".into());
    }
    for lease in &options.leases {
        check_full_ref(root, &lease.reference)?;
        if !is_full_oid(&lease.expected.0) {
            return Err(RefError::Invalid {
                name: lease.expected.0.clone(),
                reason: format!(
                    "Expected a full 40 or 64 digit commit id, got {:?}",
                    lease.expected.0
                ),
            }
            .into());
        }
        args.push(
            format!(
                "--force-with-lease={}:{}",
                lease.reference, lease.expected.0
            )
            .into(),
        );
    }
    args.push("--".into());
    args.push(remote.into());
    for target in targets {
        match target {
            PushTarget::Branch { name, to } => {
                check_name(root, name)?;
                let to = to.as_deref().unwrap_or(name);
                check_name(root, to)?;
                if !branch_exists(root, name)? {
                    return Err(RefError::Missing { name: name.clone() }.into());
                }
                args.push(format!("refs/heads/{name}:refs/heads/{to}").into());
            }
            PushTarget::Tag(name) => {
                check_name(root, name)?;
                if !tag_exists(root, name)? {
                    return Err(RefError::Missing { name: name.clone() }.into());
                }
                args.push(format!("refs/tags/{name}:refs/tags/{name}").into());
            }
            PushTarget::Delete(reference) => {
                check_full_ref(root, reference)?;
                if !(reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/")) {
                    return Err(RefError::Invalid {
                        name: reference.clone(),
                        reason: "Only a branch or a tag is deleted on the remote.".to_string(),
                    }
                    .into());
                }
                args.push(format!(":{reference}").into());
            }
        }
    }
    Ok(PreparedPush {
        args,
        remote: remote.to_string(),
    })
}

fn run_push(
    root: &Path,
    prepared: PreparedPush,
    cancel: &AtomicBool,
    timeout: Option<Duration>,
    on_event: &mut dyn FnMut(SyncEvent),
) -> Result<PushReport, PushError> {
    let mut notes = Notes::new(on_event, is_push_noise);
    let streamed = match run_streaming(
        root,
        &prepared.args,
        PUSH_COMMAND,
        &[1],
        cancel,
        timeout,
        &mut |line| notes.line(line),
    ) {
        Ok(streamed) => streamed,
        Err(StreamExit::Cancelled) => return Err(PushError::Cancelled),
        Err(StreamExit::Timeout) => return Err(PushError::Timeout),
        Err(StreamExit::Git(failure)) => return Err(PushError::Git(failure)),
    };
    let (url, updates) = parse_porcelain(&streamed.stdout)?;
    let collected = notes.finish();
    // A Git that named no address reported on no ref: a local hook, a
    // transport, or an address naming no repository said why.
    let Some(url) = url else {
        return Err(PushError::Git(GitFailure::new(
            PUSH_COMMAND,
            collected.lines.join("\n"),
        )));
    };
    if streamed.code != 0 && updates.iter().all(|update| update.outcome.moved()) {
        return Err(PushError::Git(GitFailure::new(
            PUSH_COMMAND,
            collected.lines.join("\n"),
        )));
    }
    Ok(PushReport {
        remote: prepared.remote,
        url,
        updates,
        notes: collected.notes,
    })
}

/// Lines Git prints at the end of a push that said so per ref already.
fn is_push_noise(line: &str) -> bool {
    line.starts_with("error: failed to push some refs")
        || line.starts_with("error: atomic push failed for ref")
}

/// Splits `--porcelain` output: `To <address>`, one flagged line per ref, and
/// `Done`. A flagged line that does not parse is an error rather than a ref
/// reported as something it is not; any other line is ignored.
fn parse_porcelain(stdout: &[u8]) -> Result<(Option<String>, Vec<PushUpdate>), GitFailure> {
    let mut url = None;
    let mut updates = Vec::new();
    for record in String::from_utf8_lossy(stdout).lines() {
        let record = record.trim_end_matches('\r');
        if let Some(address) = record.strip_prefix("To ") {
            url = Some(scrub(address.trim()));
        } else if let Some(update) = push_line(record)? {
            updates.push(update);
        }
    }
    Ok((url, updates))
}

fn malformed(command: &str) -> GitFailure {
    GitFailure::new(command, "unexpected output")
}

/// One flagged line of `--porcelain` output: a flag, a tab, `src:dst`, a tab,
/// and a bracketed status or a range. A line without a flag is `None`.
fn push_line(line: &str) -> Result<Option<PushUpdate>, GitFailure> {
    let mut characters = line.chars();
    let flag = characters.next().unwrap_or(' ');
    if !matches!(flag, ' ' | '*' | '+' | '!' | '-' | '=') || characters.next() != Some('\t') {
        return Ok(None);
    }
    let (refspec, summary) = characters
        .as_str()
        .split_once('\t')
        .ok_or_else(|| malformed(PUSH_COMMAND))?;
    let (source, reference) = refspec
        .split_once(':')
        .ok_or_else(|| malformed(PUSH_COMMAND))?;
    let reference = reference.trim_end();
    if reference.is_empty() {
        return Err(malformed(PUSH_COMMAND));
    }
    let (outcome, from, to) = outcome_line(flag, summary.trim_end())?;
    Ok(Some(PushUpdate {
        source: (!source.is_empty()).then(|| source.to_string()),
        reference: reference.to_string(),
        outcome,
        from,
        to,
    }))
}

fn outcome_line(
    flag: char,
    summary: &str,
) -> Result<(PushOutcome, Option<String>, Option<String>), GitFailure> {
    if let Some(rest) = summary.strip_prefix('[') {
        // `[rejected] (non-fast-forward)`: a bracketed status, then Git's
        // reason in parentheses.
        let (status, reason) = match rest.split_once("] ") {
            Some((status, reason)) => (
                status,
                Some(
                    reason
                        .strip_prefix('(')
                        .and_then(|reason| reason.strip_suffix(')'))
                        .ok_or_else(|| malformed(PUSH_COMMAND))?
                        .to_string(),
                ),
            ),
            None => (
                rest.strip_suffix(']')
                    .ok_or_else(|| malformed(PUSH_COMMAND))?,
                None,
            ),
        };
        let outcome = match (flag, status) {
            ('*', "new branch") | ('*', "new tag") => PushOutcome::New,
            ('-', "deleted") => PushOutcome::Deleted,
            ('=', "up to date") => PushOutcome::UpToDate,
            ('!', "rejected") | ('!', "remote rejected") => PushOutcome::Rejected {
                status: status.to_string(),
                reason,
            },
            _ => return Err(malformed(PUSH_COMMAND)),
        };
        return Ok((outcome, None, None));
    }
    match flag {
        ' ' => {
            let (from, to) = summary
                .split_once("..")
                .ok_or_else(|| malformed(PUSH_COMMAND))?;
            Ok((
                PushOutcome::FastForward,
                Some(from.to_string()),
                Some(to.to_string()),
            ))
        }
        '+' => {
            let range = summary
                .strip_suffix(" (forced update)")
                .ok_or_else(|| malformed(PUSH_COMMAND))?;
            let (from, to) = range
                .split_once("...")
                .ok_or_else(|| malformed(PUSH_COMMAND))?;
            Ok((
                PushOutcome::Forced,
                Some(from.to_string()),
                Some(to.to_string()),
            ))
        }
        _ => Err(malformed(PUSH_COMMAND)),
    }
}

/// How [`pull`] integrates the upstream.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PullStrategy {
    /// A merge commit when the branches diverged, a fast-forward otherwise.
    #[default]
    Merge,
    /// The local commits are replayed onto the upstream; a branch that is only
    /// behind fast-forwards.
    Rebase,
    /// Only when the branch is behind or up to date; diverged is refused.
    FastForwardOnly,
}

/// How a pull runs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PullOptions {
    pub strategy: PullStrategy,
    /// Local changes are stashed before the pull and put back after it, by
    /// Git's own `--autostash`.
    pub autostash: bool,
}

/// What a pull did to the current branch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PullOutcome {
    /// The upstream had nothing the branch lacks.
    AlreadyUpToDate,
    /// The branch moved to the upstream's commit; `from` is `None` when the
    /// branch was unborn.
    FastForward {
        from: Option<CommitHash>,
        to: CommitHash,
    },
    /// A merge commit was made.
    Merged,
    /// The local commits were replayed onto the upstream.
    Rebased,
    /// Git stopped on a conflict and left the merge or the rebase in progress.
    Conflict,
}

/// What became of the changes an autostash put away.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Autostash {
    /// Nothing was stashed: not asked for, or nothing to stash.
    NotNeeded,
    /// The changes are back in the working tree.
    Applied,
    /// Putting them back conflicted: the paths are unmerged and the entry
    /// stays in the stash list.
    Conflict,
    /// The pull stopped on a conflict; Git keeps the stashed changes itself
    /// and puts them back when the operation is finished or aborted.
    Kept,
}

/// What a pull did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullReport {
    /// The upstream the branch has configured, as the person sees it:
    /// `origin/main`.
    pub upstream: String,
    pub outcome: PullOutcome,
    pub autostash: Autostash,
    /// Scrubbed lines Git printed besides progress and what the outcome says
    /// in words, conflict lines included, at most [`MAX_NOTES`].
    pub notes: Vec<String>,
}

/// Why a pull did not happen.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PullError {
    /// `HEAD` is detached: there is no branch to pull into.
    Detached,
    /// The current branch has no upstream configured.
    NoUpstream {
        branch: String,
    },
    /// The upstream configuration names something that is not a branch.
    Invalid(String),
    /// [`PullStrategy::FastForwardOnly`] and the branches diverged; nothing
    /// changed.
    Diverged,
    /// Local changes are in the way and autostash was off; the text is Git's
    /// first error line. Nothing changed.
    LocalChanges(String),
    Git(GitFailure),
    Cancelled,
    Timeout,
}

impl PullError {
    /// The kind of a failure, in the terms the activity list shows.
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Git(failure) => FailureKind::classify(&failure.stderr),
            Self::Timeout => FailureKind::Timeout,
            Self::Detached
            | Self::NoUpstream { .. }
            | Self::Invalid(_)
            | Self::Diverged
            | Self::LocalChanges(_)
            | Self::Cancelled => FailureKind::Other,
        }
    }
}

impl fmt::Display for PullError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Detached => {
                write!(
                    formatter,
                    "HEAD is detached; there is no branch to pull into."
                )
            }
            Self::NoUpstream { branch } => {
                write!(formatter, "{branch} has no upstream to pull from.")
            }
            Self::Invalid(reason) => write!(formatter, "{reason}"),
            Self::Diverged => write!(
                formatter,
                "The branches diverged: a fast-forward is not possible; merge or rebase instead."
            ),
            Self::LocalChanges(line) => write!(formatter, "Nothing was pulled. {line}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Cancelled => write!(formatter, "cancelled"),
            Self::Timeout => write!(formatter, "Git did not finish in time."),
        }
    }
}

impl std::error::Error for PullError {}

impl From<GitFailure> for PullError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// The exit statuses of a pull that said something worth reading before it is
/// judged: 1 for a merge or a rebase that stopped, or for a working tree in
/// the way; 2 for a merge that could not start; 128 for a fast-forward that
/// was not possible.
const PULL_READ_CODES: [i32; 3] = [1, 2, 128];

/// Pulls the upstream of the current branch into it with `git pull`.
///
/// The branch and its upstream are read here first: a detached `HEAD` and a
/// branch without an upstream are refused before Git runs. The strategy is
/// Git's on the command line whatever the configuration says, and so is the
/// autostash. What Git did is read from what it printed — the fetch's
/// progress, hints and errors on stderr, and what the merge or the rebase
/// said on stdout — and from `HEAD` before and after; a pull that stopped on a
/// conflict is [`PullOutcome::Conflict`], with Git's conflict lines in the
/// notes and the operation left for [`super::ongoing`] to continue. What
/// became of an autostash is read from the index as well, once Git is done.
pub fn pull(
    root: &Path,
    options: &PullOptions,
    cancel: &AtomicBool,
    timeout: Option<Duration>,
    on_event: &mut dyn FnMut(SyncEvent),
) -> Result<PullReport, PullError> {
    let Some(branch) = optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])? else {
        return Err(PullError::Detached);
    };
    let upstream = match upstream_of(root, &branch)? {
        UpstreamLookup::None => return Err(PullError::NoUpstream { branch }),
        UpstreamLookup::Invalid(reason) => return Err(PullError::Invalid(reason)),
        UpstreamLookup::Found(upstream) => upstream,
    };
    let before = head(root)?;
    let args = pull_args(options);
    let mut notes = Notes::new(on_event, is_pull_detail);
    let streamed = match run_streaming(
        root,
        &args,
        PULL_COMMAND,
        &PULL_READ_CODES,
        cancel,
        timeout,
        &mut |line| notes.line(line),
    ) {
        Ok(streamed) => streamed,
        Err(StreamExit::Cancelled) => return Err(PullError::Cancelled),
        Err(StreamExit::Timeout) => return Err(PullError::Timeout),
        Err(StreamExit::Git(failure)) => return Err(PullError::Git(failure)),
    };
    // The merge or the rebase says what it did on stdout, after everything
    // the fetch said on stderr.
    for line in String::from_utf8_lossy(&streamed.stdout).lines() {
        notes.line(line);
    }
    let after = head(root)?;
    let collected = notes.finish();
    let mut report = pull_report(
        &upstream,
        streamed.code,
        &collected.lines,
        before,
        after,
        collected.notes,
    )?;
    if options.autostash {
        settle_autostash(root, &mut report)?;
    }
    Ok(report)
}

/// Settles what became of the autostash from the repository itself when the
/// pull finished and Git's words left it open: changes that came back
/// conflicted leave the index unmerged, and an autostash a finished pull put
/// back without a conflict was applied, whatever Git called that. A pull that
/// stopped on a conflict keeps the autostash for the operation, said or not.
fn settle_autostash(root: &Path, report: &mut PullReport) -> Result<(), GitFailure> {
    if report.autostash == Autostash::Applied || matches!(report.outcome, PullOutcome::Conflict) {
        return Ok(());
    }
    if super::ongoing::conflicts(root)?.is_empty() {
        if report.autostash == Autostash::Kept {
            report.autostash = Autostash::Applied;
        }
    } else {
        report.autostash = Autostash::Conflict;
    }
    Ok(())
}

fn pull_args(options: &PullOptions) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-c".into(),
        "credential.interactive=never".into(),
        "pull".into(),
        "--progress".into(),
    ];
    match options.strategy {
        PullStrategy::Merge => args.extend(["--no-rebase".into(), "--ff".into()]),
        PullStrategy::Rebase => args.push("--rebase".into()),
        PullStrategy::FastForwardOnly => args.push("--ff-only".into()),
    }
    args.push(
        if options.autostash {
            "--autostash"
        } else {
            "--no-autostash"
        }
        .into(),
    );
    args
}

fn head(root: &Path) -> Result<Option<CommitHash>, GitFailure> {
    optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?
        .map(|oid| full_oid(HEAD_COMMAND, &oid))
        .transpose()
}

/// The lines of a pull that say what became of the autostash or how far the
/// rebase is; the report says them in words. Git words the autostash two
/// ways: up to 2.54 in a line or two, since 2.55 as a wrapped paragraph.
fn is_pull_detail(line: &str) -> bool {
    line.starts_with("Created autostash:")
        || line.starts_with("Applied autostash.")
        || line.starts_with("Applying autostash resulted in conflicts.")
        || line.starts_with("Your local changes are stashed, however applying them")
        || line.starts_with("resulted in conflicts.  You can either resolve the conflicts")
        || line.starts_with("and then discard the stash with \"git stash drop\"")
        || line.starts_with("do not want to resolve them now, run \"git reset --hard\"")
        || line.starts_with("apply the local changes later by running \"git stash pop\".")
        || line.starts_with("Autostash exists; creating a new stash entry.")
        || line.starts_with("Your changes are safe in the stash.")
        || line.starts_with("You can run \"git stash pop\"")
        || line.starts_with("When finished, apply stashed changes")
        || line.starts_with("Rebasing (")
}

/// What became of an autostash, from the lines Git printed about it: the
/// words are the same for a pull, a merge and a rebase, and nothing said
/// means nothing was stashed. An operation that stopped keeps its autostash
/// without saying more, which [`settle_autostash`] settles from the index.
pub(super) fn autostash_from(lines: &[String]) -> Autostash {
    let said = |needle: &str| lines.iter().any(|line| line.contains(needle));
    if said("Applying autostash resulted in conflicts.")
        || said("Your local changes are stashed, however applying them")
    {
        Autostash::Conflict
    } else if said("Applied autostash.") {
        Autostash::Applied
    } else if said("Created autostash:") || said("Autostash exists; creating a new stash entry.") {
        Autostash::Kept
    } else {
        Autostash::NotNeeded
    }
}

/// Reads what a pull did from its exit status and what it printed on either
/// stream, and from `HEAD` before and after.
fn pull_report(
    upstream: &Upstream,
    code: i32,
    lines: &[String],
    before: Option<CommitHash>,
    after: Option<CommitHash>,
    notes: Vec<String>,
) -> Result<PullReport, PullError> {
    let said = |needle: &str| lines.iter().any(|line| line.contains(needle));
    let autostash = autostash_from(lines);
    let report = |outcome| PullReport {
        upstream: upstream.label.clone(),
        outcome,
        autostash,
        notes,
    };
    if code == 0 {
        let outcome = if said("Merge made by") {
            PullOutcome::Merged
        } else if said("Successfully rebased and updated") {
            PullOutcome::Rebased
        } else if let Some(to) = after.filter(|to| Some(to) != before.as_ref()) {
            PullOutcome::FastForward { from: before, to }
        } else {
            PullOutcome::AlreadyUpToDate
        };
        return Ok(report(outcome));
    }
    if said("CONFLICT (") || said("Automatic merge failed") || said("could not apply") {
        return Ok(report(PullOutcome::Conflict));
    }
    if said("Not possible to fast-forward") {
        return Err(PullError::Diverged);
    }
    if let Some(line) = lines
        .iter()
        .find(|line| line.contains(OVERWRITTEN_BY_MERGE) || line.contains(STASH_FIRST))
    {
        return Err(PullError::LocalChanges(line.clone()));
    }
    Err(PullError::Git(GitFailure::new(
        PULL_COMMAND,
        lines.join("\n"),
    )))
}

/// Reads Git's stderr lines as they arrive: progress is reported and dropped,
/// everything else is kept scrubbed, and what `skip` does not name is a note
/// too, up to [`MAX_NOTES`]; the rest is counted.
struct Notes<'a> {
    event: &'a mut dyn FnMut(SyncEvent),
    skip: fn(&str) -> bool,
    lines: Vec<String>,
    notes: Vec<String>,
    dropped: usize,
}

impl<'a> Notes<'a> {
    fn new(event: &'a mut dyn FnMut(SyncEvent), skip: fn(&str) -> bool) -> Self {
        Self {
            event,
            skip,
            lines: Vec::new(),
            notes: Vec::new(),
            dropped: 0,
        }
    }

    fn line(&mut self, line: &str) {
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }
        if let Some(progress) = progress_line(line) {
            (self.event)(SyncEvent::Progress(progress));
            return;
        }
        let text = scrub(line.trim());
        if text.is_empty() {
            return;
        }
        self.lines.push(text.clone());
        if (self.skip)(&text) {
            return;
        }
        if self.notes.len() >= MAX_NOTES {
            self.dropped += 1;
            return;
        }
        self.notes.push(text.clone());
        (self.event)(SyncEvent::Note(text));
    }

    fn finish(mut self) -> Collected {
        if self.dropped > 0 {
            self.notes
                .push(format!("… and {} more lines", self.dropped));
        }
        Collected {
            lines: self.lines,
            notes: self.notes,
        }
    }
}

struct Collected {
    lines: Vec<String>,
    notes: Vec<String>,
}

/// The upstream a branch has configured.
struct Upstream {
    /// `origin/main`, or `main` for a local upstream: what the person sees.
    label: String,
    /// The ref the repository holds for it: `refs/remotes/origin/main`, or
    /// `refs/heads/main`.
    tracking: String,
}

enum UpstreamLookup {
    None,
    Invalid(String),
    Found(Upstream),
}

/// The upstream `branch` is configured with, judged before anything reaches
/// Git as part of a revision: a remote's name and a branch name, or `.` and a
/// local branch.
fn upstream_of(root: &Path, branch: &str) -> Result<UpstreamLookup, GitFailure> {
    let remote = optional(
        root,
        ["config", "--get", &format!("branch.{branch}.remote")],
    )?;
    let merge = optional(root, ["config", "--get", &format!("branch.{branch}.merge")])?;
    let (Some(remote), Some(merge)) = (remote, merge) else {
        return Ok(UpstreamLookup::None);
    };
    let Some(name) = merge.strip_prefix("refs/heads/") else {
        return Ok(UpstreamLookup::Invalid(format!(
            "The upstream of {branch} is {merge}, which is not a branch."
        )));
    };
    if remote == "." {
        return Ok(UpstreamLookup::Found(Upstream {
            label: name.to_string(),
            tracking: format!("refs/heads/{name}"),
        }));
    }
    if check_remote_name(&remote).is_err() || check_name(root, name).is_err() {
        return Ok(UpstreamLookup::Invalid(format!(
            "The upstream of {branch} is not configured as a remote branch."
        )));
    }
    Ok(UpstreamLookup::Found(Upstream {
        label: format!("{remote}/{name}"),
        tracking: format!("refs/remotes/{remote}/{name}"),
    }))
}

/// What [`fast_forward`] did to the branch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FastForwardOutcome {
    /// The branch moved onto the commit its upstream ref holds.
    FastForwarded,
    /// The branch already had every commit of its upstream.
    AlreadyUpToDate,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FastForwardReport {
    pub branch: String,
    /// The upstream as the person sees it: `origin/main`.
    pub upstream: String,
    /// The commit the branch was at, and the commit it is at now.
    pub from: CommitHash,
    pub to: CommitHash,
}

impl FastForwardReport {
    pub fn outcome(&self) -> FastForwardOutcome {
        if self.from == self.to {
            FastForwardOutcome::AlreadyUpToDate
        } else {
            FastForwardOutcome::FastForwarded
        }
    }
}

/// Why a branch was not fast-forwarded.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FastForwardError {
    /// The branch has no upstream configured.
    NoUpstream {
        branch: String,
    },
    /// The configured upstream ref is not there: the remote branch was
    /// deleted and pruned.
    UpstreamGone {
        upstream: String,
    },
    Invalid(String),
    /// The branch and its upstream each have commits the other lacks.
    Diverged {
        branch: String,
        upstream: String,
        ahead: u32,
        behind: u32,
    },
    /// The branch is checked out in another worktree; Git refuses to move it
    /// from here.
    CheckedOutElsewhere {
        branch: String,
        path: PathBuf,
    },
    /// The branch does not exist, or its name was refused.
    Ref(RefError),
    /// Git refused: the working tree is in the way, or an operation is in
    /// progress. Nothing changed.
    Git(GitFailure),
}

impl FastForwardError {
    /// The kind of a failure, in the terms the activity list shows.
    pub fn kind(&self) -> FailureKind {
        match self {
            Self::Git(failure) => FailureKind::classify(&failure.stderr),
            _ => FailureKind::Other,
        }
    }
}

impl fmt::Display for FastForwardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoUpstream { branch } => {
                write!(formatter, "{branch} has no upstream to fast-forward to.")
            }
            Self::UpstreamGone { upstream } => write!(
                formatter,
                "The upstream {upstream} is gone; fetch, or unset the upstream."
            ),
            Self::Invalid(reason) => write!(formatter, "{reason}"),
            Self::Diverged {
                branch,
                upstream,
                ahead,
                behind,
            } => write!(
                formatter,
                "{branch} and {upstream} diverged ({ahead} and {behind} commits); a fast-forward is not possible."
            ),
            Self::CheckedOutElsewhere { branch, path } => write!(
                formatter,
                "{} is checked out in {}; fast-forward it there.",
                branch,
                path.display()
            ),
            Self::Ref(error) => write!(formatter, "{error}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for FastForwardError {}

impl From<GitFailure> for FastForwardError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

impl From<RefError> for FastForwardError {
    fn from(error: RefError) -> Self {
        Self::Ref(error)
    }
}

/// Moves `branch` onto the commit its upstream ref holds, as the sidebar
/// shows it: nothing is fetched.
///
/// The relation of the two refs is read first, so a branch that has commits
/// of its own is not moved: diverged is refused with the counts, and a branch
/// that is only ahead stays as it is. The current branch is moved with
/// `git merge --ff-only`, with Git's own refusal when the working tree is in
/// the way; any other branch is moved with a local `fetch` that cannot move it
/// other than forward, and a branch checked out in another worktree is
/// refused here, since Git refuses it anyway.
pub fn fast_forward(root: &Path, branch: &str) -> Result<FastForwardReport, FastForwardError> {
    check_name(root, branch)?;
    let current = optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let Some(state) = branch_states(root)?
        .into_iter()
        .find(|state| state.name == branch)
    else {
        return Err(RefError::Missing {
            name: branch.to_string(),
        }
        .into());
    };
    let upstream = match upstream_of(root, branch)? {
        UpstreamLookup::None => {
            return Err(FastForwardError::NoUpstream {
                branch: branch.to_string(),
            });
        }
        UpstreamLookup::Invalid(reason) => return Err(FastForwardError::Invalid(reason)),
        UpstreamLookup::Found(upstream) => upstream,
    };
    if !ref_exists(root, &upstream.tracking)? {
        return Err(FastForwardError::UpstreamGone {
            upstream: upstream.label.clone(),
        });
    }
    let (ahead, behind) = relation(root, branch, &upstream)?;
    if ahead > 0 && behind > 0 {
        return Err(FastForwardError::Diverged {
            branch: branch.to_string(),
            upstream: upstream.label.clone(),
            ahead,
            behind,
        });
    }
    if behind == 0 {
        return Ok(FastForwardReport {
            branch: branch.to_string(),
            upstream: upstream.label.clone(),
            from: state.head.clone(),
            to: state.head,
        });
    }
    let full = format!("refs/heads/{branch}");
    if current.as_deref() == Some(branch) {
        run_git(
            root,
            ["merge", "--ff-only", "--", upstream.tracking.as_str()],
            &[0],
            &[],
        )?;
    } else {
        if let Some(path) = &state.worktree {
            return Err(FastForwardError::CheckedOutElsewhere {
                branch: branch.to_string(),
                path: path.clone(),
            });
        }
        let spec = format!("{}:{full}", upstream.tracking);
        run_git(
            root,
            [
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                ".",
                spec.as_str(),
            ],
            &[0],
            &[],
        )?;
    }
    let shown = "git rev-parse --verify --quiet <branch>";
    let to = optional(root, ["rev-parse", "--verify", "--quiet", full.as_str()])?
        .map(|oid| full_oid(shown, &oid))
        .transpose()?
        .ok_or_else(|| {
            GitFailure::new(shown, "The branch names no commit after the fast-forward")
        })?;
    Ok(FastForwardReport {
        branch: branch.to_string(),
        upstream: upstream.label.clone(),
        from: state.head,
        to,
    })
}

/// How many commits each side has that the other lacks: ahead and behind.
fn relation(root: &Path, branch: &str, upstream: &Upstream) -> Result<(u32, u32), GitFailure> {
    let range = format!("refs/heads/{branch}...{}", upstream.tracking);
    let output = run_git(
        root,
        ["rev-list", "--left-right", "--count", range.as_str()],
        &[0],
        &[],
    )?;
    let text = String::from_utf8_lossy(&output.stdout);
    let Some((ahead, behind)) = text.trim().split_once('\t') else {
        return Err(malformed(COUNT_COMMAND));
    };
    let parse = |count: &str| {
        count
            .trim()
            .parse::<u32>()
            .map_err(|_| malformed(COUNT_COMMAND))
    };
    Ok((parse(ahead)?, parse(behind)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(text: &str) -> CommitHash {
        CommitHash(text.to_string())
    }

    fn upstream() -> Upstream {
        Upstream {
            label: "origin/main".to_string(),
            tracking: "refs/remotes/origin/main".to_string(),
        }
    }

    #[test]
    fn a_porcelain_line_keeps_what_git_said() {
        let new = push_line("*\trefs/heads/feature:refs/heads/feature\t[new branch]")
            .unwrap()
            .unwrap();
        assert_eq!(new.outcome, PushOutcome::New);
        assert_eq!(new.name(), "feature");
        assert_eq!(new.source.as_deref(), Some("refs/heads/feature"));

        let renamed = push_line("*\trefs/heads/main:refs/heads/renamed\t[new branch]")
            .unwrap()
            .unwrap();
        assert_eq!(
            (renamed.name(), renamed.source.as_deref().unwrap()),
            ("renamed", "refs/heads/main")
        );

        let fast = push_line(" \trefs/heads/main:refs/heads/main\t2ea5418..becf512")
            .unwrap()
            .unwrap();
        assert_eq!(fast.outcome, PushOutcome::FastForward);
        assert_eq!(
            (fast.from.as_deref(), fast.to.as_deref()),
            (Some("2ea5418"), Some("becf512"))
        );

        let forced =
            push_line("+\trefs/heads/main:refs/heads/main\tf9066cf...51f674e (forced update)")
                .unwrap()
                .unwrap();
        assert_eq!(forced.outcome, PushOutcome::Forced);
        assert_eq!(
            (forced.from.as_deref(), forced.to.as_deref()),
            (Some("f9066cf"), Some("51f674e"))
        );

        let tag = push_line("*\trefs/tags/v2:refs/tags/v2\t[new tag]")
            .unwrap()
            .unwrap();
        assert_eq!((tag.name(), tag.outcome.clone()), ("v2", PushOutcome::New));

        let deleted = push_line("-\t:refs/heads/other\t[deleted]")
            .unwrap()
            .unwrap();
        assert_eq!(deleted.source, None);
        assert_eq!(deleted.outcome, PushOutcome::Deleted);

        let same = push_line("=\trefs/heads/main:refs/heads/main\t[up to date]")
            .unwrap()
            .unwrap();
        assert_eq!(same.outcome, PushOutcome::UpToDate);

        let refused =
            push_line("!\trefs/heads/main:refs/heads/main\t[rejected] (non-fast-forward)")
                .unwrap()
                .unwrap();
        assert_eq!(
            refused.outcome,
            PushOutcome::Rejected {
                status: "rejected".to_string(),
                reason: Some("non-fast-forward".to_string()),
            }
        );
        assert!(refused.outcome.needs_lease());
        assert!(!refused.outcome.moved());

        let hook = push_line(
            "!\trefs/heads/main:refs/heads/main\t[remote rejected] (pre-receive hook declined)",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            hook.outcome,
            PushOutcome::Rejected {
                status: "remote rejected".to_string(),
                reason: Some("pre-receive hook declined".to_string()),
            }
        );
        assert!(!hook.outcome.needs_lease());

        assert_eq!(push_line("Done").unwrap(), None);
        assert_eq!(push_line("To /tmp/bare").unwrap(), None);
        assert!(push_line("!\trefs/heads/main\t[rejected]").is_err());
        assert_eq!(
            push_line("?\trefs/heads/main:refs/heads/main\t[odd]").unwrap(),
            None
        );
        assert!(push_line("+\trefs/heads/main:refs/heads/main\t[forced]").is_err());
    }

    #[test]
    fn a_porcelain_listing_names_its_address_and_its_refs() {
        let stdout = b"To /tmp/bare.git\n \trefs/heads/main:refs/heads/main\t2ea5418..becf512\n*\trefs/heads/feature:refs/heads/feature\t[new branch]\n-\t:refs/tags/v1\t[deleted]\nDone\n";
        let (url, updates) = parse_porcelain(stdout).unwrap();
        assert_eq!(url.as_deref(), Some("/tmp/bare.git"));
        assert_eq!(updates.len(), 3);
        assert!(updates.iter().all(|update| update.outcome.moved()));

        let (url, updates) = parse_porcelain(b"To https://user:tok@h/o/r.git?x=1\n").unwrap();
        assert_eq!(url.as_deref(), Some("https://h/o/r.git"));
        assert!(updates.is_empty());
    }

    #[test]
    fn a_report_counts_what_moved_and_what_was_refused() {
        let update = |outcome| PushUpdate {
            source: Some("refs/heads/main".to_string()),
            reference: "refs/heads/main".to_string(),
            outcome,
            from: None,
            to: None,
        };
        let refused = PushOutcome::Rejected {
            status: "rejected".to_string(),
            reason: Some("non-fast-forward".to_string()),
        };
        let partial = PushReport {
            remote: "origin".to_string(),
            url: String::new(),
            updates: vec![update(PushOutcome::New), update(refused.clone())],
            notes: Vec::new(),
        };
        assert_eq!((partial.moved(), partial.rejected()), (1, 1));
        assert!(partial.partial());
        assert!(partial.needs_lease());

        let nothing = PushReport {
            updates: vec![update(refused)],
            ..partial.clone()
        };
        assert_eq!((nothing.moved(), nothing.rejected()), (0, 1));
        assert!(!nothing.partial());
        assert!(nothing.needs_lease());

        let all = PushReport {
            updates: vec![update(PushOutcome::FastForward), update(PushOutcome::New)],
            ..partial
        };
        assert_eq!((all.moved(), all.rejected()), (2, 0));
        assert!(!all.partial());
        assert!(!all.needs_lease());
    }

    #[test]
    fn pull_arguments_name_the_strategy_and_the_autostash() {
        let args = |options: &PullOptions| {
            pull_args(options)
                .into_iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            args(&PullOptions::default()),
            [
                "-c",
                "credential.interactive=never",
                "pull",
                "--progress",
                "--no-rebase",
                "--ff",
                "--no-autostash"
            ]
        );
        assert_eq!(
            args(&PullOptions {
                strategy: PullStrategy::Rebase,
                autostash: true
            }),
            [
                "-c",
                "credential.interactive=never",
                "pull",
                "--progress",
                "--rebase",
                "--autostash"
            ]
        );
        assert_eq!(
            args(&PullOptions {
                strategy: PullStrategy::FastForwardOnly,
                autostash: false
            }),
            [
                "-c",
                "credential.interactive=never",
                "pull",
                "--progress",
                "--ff-only",
                "--no-autostash"
            ]
        );
    }

    #[test]
    fn a_pull_is_read_from_what_git_printed() {
        let before = Some(oid(&"a".repeat(40)));
        let after = Some(oid(&"b".repeat(40)));
        let lines = |lines: &[&str]| {
            lines
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
        };
        let read = |code: i32, printed: &[&str]| {
            pull_report(
                &upstream(),
                code,
                &lines(printed),
                before.clone(),
                after.clone(),
                Vec::new(),
            )
        };
        let fast_forward = PullOutcome::FastForward {
            from: before.clone(),
            to: after.clone().unwrap(),
        };

        // The fetch's lines are on stderr and the merge's on stdout; the
        // order between them is Git's.
        let fast = read(
            0,
            &[
                "remote: Enumerating objects: 5, done.",
                "   a..b  main -> origin/main",
                "Updating a..b",
                "Fast-forward",
            ],
        )
        .unwrap();
        assert_eq!(fast.outcome, fast_forward);
        assert_eq!(
            (fast.autostash, fast.upstream.as_str()),
            (Autostash::NotNeeded, "origin/main")
        );

        // A rebase that only fast-forwarded prints nothing but the fetch.
        let silent = read(0, &["   a..b  main -> origin/main"]).unwrap();
        assert_eq!(silent.outcome, fast_forward);

        let stashed = read(
            0,
            &[
                "Created autostash: 1a2b3c4",
                "Merge made by the 'ort' strategy.",
                "Applied autostash.",
            ],
        )
        .unwrap();
        assert_eq!(
            (stashed.outcome, stashed.autostash),
            (PullOutcome::Merged, Autostash::Applied)
        );

        let rebased = read(
            0,
            &[
                "Rebasing (1/2)",
                "Successfully rebased and updated refs/heads/main.",
            ],
        )
        .unwrap();
        assert_eq!(rebased.outcome, PullOutcome::Rebased);

        let unsaved = read(
            0,
            &[
                "Created autostash: 1a2b3c4",
                "Fast-forward",
                "Applying autostash resulted in conflicts.",
                "Your changes are safe in the stash.",
            ],
        )
        .unwrap();
        assert_eq!(
            (&unsaved.outcome, unsaved.autostash),
            (&fast_forward, Autostash::Conflict)
        );

        // Since Git 2.55 the same thing is said as a wrapped paragraph.
        let unsaved_since_2_55 = read(
            0,
            &[
                "Created autostash: 1a2b3c4",
                "Fast-forward",
                "Your local changes are stashed, however applying them",
                "resulted in conflicts.  You can either resolve the conflicts",
                "and then discard the stash with \"git stash drop\", or, if you",
                "do not want to resolve them now, run \"git reset --hard\" and",
                "apply the local changes later by running \"git stash pop\".",
            ],
        )
        .unwrap();
        assert_eq!(
            (&unsaved_since_2_55.outcome, unsaved_since_2_55.autostash),
            (&fast_forward, Autostash::Conflict)
        );

        let stopped = read(
            1,
            &[
                "Auto-merging f.txt",
                "CONFLICT (content): Merge conflict in f.txt",
                "Automatic merge failed; fix conflicts and then commit the result.",
            ],
        )
        .unwrap();
        assert_eq!(
            (stopped.outcome, stopped.autostash),
            (PullOutcome::Conflict, Autostash::NotNeeded)
        );

        let replayed = read(
            1,
            &[
                "Rebasing (1/2)",
                "error: could not apply 1a2b3c4... ours",
                "Could not apply 1a2b3c4... # ours",
            ],
        )
        .unwrap();
        assert_eq!(replayed.outcome, PullOutcome::Conflict);

        let kept = read(
            1,
            &[
                "Created autostash: 1a2b3c4",
                "CONFLICT (content): Merge conflict in f.txt",
            ],
        )
        .unwrap();
        assert_eq!(
            (kept.outcome, kept.autostash),
            (PullOutcome::Conflict, Autostash::Kept)
        );

        // A rebase that stops keeps the autostash in its directory and says so
        // with yet other words.
        let saved_for_later = read(
            1,
            &[
                "Rebasing (1/2)",
                "error: could not apply 1a2b3c4... ours",
                "Autostash exists; creating a new stash entry.",
                "Your changes are safe in the stash.",
            ],
        )
        .unwrap();
        assert_eq!(
            (saved_for_later.outcome, saved_for_later.autostash),
            (PullOutcome::Conflict, Autostash::Kept)
        );

        let diverged = read(
            128,
            &[
                "hint: Diverging branches can't be fast-forwarded, you need to either:",
                "fatal: Not possible to fast-forward, aborting.",
            ],
        )
        .unwrap_err();
        assert_eq!(diverged, PullError::Diverged);

        let dirty = read(
            1,
            &[
                "error: Your local changes to the following files would be overwritten by merge:",
                "\tf.txt",
                "Please commit your changes or stash them before you merge.",
                "Aborting",
            ],
        )
        .unwrap_err();
        assert_eq!(
            dirty,
            PullError::LocalChanges(
                "error: Your local changes to the following files would be overwritten by merge:"
                    .to_string()
            )
        );

        let untracked = read(
            2,
            &[
                "Please commit your changes or stash them before you merge.",
                "Aborting",
            ],
        )
        .unwrap_err();
        assert_eq!(
            untracked,
            PullError::LocalChanges(
                "Please commit your changes or stash them before you merge.".to_string()
            )
        );

        let other = read(128, &["fatal: bad object"]).unwrap_err();
        match other {
            PullError::Git(failure) => assert!(failure.stderr.contains("fatal: bad object")),
            other => panic!("expected a Git failure, got {other:?}"),
        }
    }

    #[test]
    fn what_git_says_of_a_stash_and_a_rebase_is_not_a_note() {
        assert!(is_pull_detail("Created autostash: 1a2b3c4"));
        assert!(is_pull_detail(
            "Your local changes are stashed, however applying them"
        ));
        assert!(is_pull_detail(
            "apply the local changes later by running \"git stash pop\"."
        ));
        assert!(is_pull_detail(
            "Autostash exists; creating a new stash entry."
        ));
        assert!(is_pull_detail("Rebasing (2/3)"));
        assert!(!is_pull_detail(
            "CONFLICT (content): Merge conflict in f.txt"
        ));
        assert!(is_push_noise(
            "error: failed to push some refs to '/tmp/bare'"
        ));
        assert!(!is_push_noise("remote: policy: no direct pushes to main"));
    }
}
