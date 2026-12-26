//! The reflog of `HEAD`: where it has been, which of those commits no ref
//! names any more, and branches created from such a commit without moving
//! `HEAD`.
//!
//! [`reflog`] reads what Git itself wrote down, newest first, and changes
//! nothing. Git keeps that record per worktree and only while
//! `core.logAllRefUpdates` is on, so an empty list is a valid answer — a
//! repository with the log off, one whose log was expired, one whose branch has
//! no commit yet — and never an error. Entries that name the same commit as the
//! entry before them are kept, because Git's own list is the truth and a
//! checkout, a reset and a commit that moved nothing all left a line.
//!
//! Two more readings tell a commit in that list apart from a commit that can be
//! recovered, and both are one Git call for the whole list. `present` is asked
//! of `git cat-file --batch-check`, which answers for every object at once: an
//! entry whose object is gone — pruned, expired, or never in this repository —
//! is `present == false`, and such an entry is never something to offer as
//! recoverable, whatever else it says. Git 2.54's own walk skips such an entry
//! without a word — it gets no line and not even a selector — so in practice
//! every entry above is present; the reading is made anyway, because that is one
//! build's behaviour and not a promise. `lost` is asked of `git rev-list --not
//! --all --stdin`, which prints exactly the commits of its input that no ref
//! reaches, branches, tags, remote-tracking refs, the stash and `HEAD` alike: an
//! entry is lost when its own id is among them, and only when its object is
//! still there to be pointed at.
//!
//! [`branch_from`] is the way back: it creates a branch at the commit an entry
//! names, without moving `HEAD`, so the working tree and the index stay as they
//! are and the commit stops being lost. The name is judged as
//! [`super::ref_ops::check_name`] judges it, a name that exists is refused, and
//! the object has to be there for the ref to point at.

use std::{collections::HashSet, fmt, path::Path};

use pitui_core::CommitHash;

use crate::GitFailure;

use super::{
    full_oid, is_full_oid, lossy, optional,
    ref_ops::{RefError, Start, branch_exists, check_name, create_branch},
    run_git,
};

/// The commands whose names a failure of this module reports, without an
/// object id or a path in them: those belong in what Git said.
const REFLOG_COMMAND: &str =
    "git log -g --format=<commit, short, selector, description, date> --max-count=<n> HEAD";
const HEAD_COMMAND: &str = "git rev-parse --verify --quiet HEAD";

/// `--format` of the `git log -g` that walks the reflog: five NUL-separated
/// fields per entry, `%gd` being the selector and `%gs` what Git wrote down.
const REFLOG_FORMAT: &str = "--format=%H%x00%h%x00%gd%x00%gs%x00%ci";

/// Entries one reading returns at most: the reflog of a busy worktree grows for
/// as long as the repository lives, and a list is a list.
pub const MAX_REFLOG: usize = 10_000;

/// One line of the reflog of `HEAD`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReflogEntry {
    pub oid: CommitHash,
    /// Abbreviated the way Git abbreviates it here.
    pub short: String,
    /// How the entry is named where it can be used: `HEAD@{0}`, newest first.
    pub selector: String,
    /// What Git wrote down: `commit: Fix`, `reset: moving to abc1234`,
    /// `checkout: moving from main to side`.
    pub description: String,
    /// When it happened, in the format Git prints `%ci`: ISO 8601 with a space
    /// between the date and the time.
    pub time: String,
    /// The object the entry names is still in this repository. An entry whose
    /// object is gone is never offered as recoverable: there is nothing to point
    /// a branch at.
    pub present: bool,
    /// No ref reaches the commit — no branch, no tag, no remote-tracking ref, no
    /// stash and not `HEAD` — so nothing but this list names it. Read only for
    /// an entry whose object is still there; an entry whose object is gone counts
    /// as lost too, since no ref can reach an object that is not there.
    pub lost: bool,
}

/// Reads the last `limit` places `HEAD` has been in the worktree at `root`,
/// newest first, each with whether its object is still there and whether any ref
/// still reaches it.
///
/// `limit` is capped at [`MAX_REFLOG`] and never below one. An empty list means
/// Git kept no record: the reflog is off, it was expired, or the branch has no
/// commit yet.
pub fn reflog(root: &Path, limit: usize) -> Result<Vec<ReflogEntry>, GitFailure> {
    if head(root)?.is_none() {
        return Ok(Vec::new());
    }
    let limit = limit.clamp(1, MAX_REFLOG);
    let output = run_git(
        root,
        [
            "log",
            "-g",
            // A signature or a note would be printed above or below the record.
            "--no-show-signature",
            "--no-notes",
            REFLOG_FORMAT,
            &format!("--max-count={limit}"),
            "HEAD",
        ],
        &[0],
        &[],
    )?;
    let mut entries = entries_from(&output.stdout)?;
    if entries.is_empty() {
        return Ok(entries);
    }
    let present = present_objects(root, &entries)?;
    let lost = lost_commits(root, &entries, &present)?;
    for entry in &mut entries {
        entry.present = present.contains(&entry.oid.0);
        entry.lost = !entry.present || lost.contains(&entry.oid.0);
    }
    Ok(entries)
}

/// Creates the local branch `name` at the commit `oid` names, without moving
/// `HEAD`: the working tree, the index and the current branch stay as they are,
/// and the commit has a ref reaching it from then on.
///
/// The object has to be there — an entry whose object is gone is not something
/// to recover — the name has to be a branch name Git accepts, and a branch of
/// that name must not exist. The branch tracks nothing.
pub fn branch_from(root: &Path, name: &str, oid: &CommitHash) -> Result<(), ReflogError> {
    if !is_full_oid(&oid.0) {
        return Err(ReflogError::Refusal(format!(
            "{} is not a full commit id, so this client will not hand it to Git; no Git command \
             was run",
            oid.0
        )));
    }
    // The `^{commit}` suffix keeps a blob or tree object id from being counted
    // as a commit that could be pointed at.
    let named = format!("{}^{{commit}}", oid.0);
    let output = run_git(root, ["cat-file", "-e", named.as_str()], &[0, 1, 128], &[])?;
    if !output.status.success() {
        return Err(ReflogError::Missing(oid.clone()));
    }
    check_name(root, name).map_err(|error| match error {
        RefError::Git(failure) => ReflogError::Git(failure),
        other => ReflogError::Refusal(format!(
            "{name:?} is not a branch name this client hands to Git: {other}; no Git command was \
             run"
        )),
    })?;
    if branch_exists(root, name)? {
        return Err(ReflogError::Refusal(format!(
            "A branch called {name:?} exists already, so it cannot be created again; no Git \
             command was run"
        )));
    }
    create_branch(root, name, &Start::Commit(oid.clone()), false).map_err(|error| match error {
        RefError::Git(failure) => ReflogError::Git(failure),
        other => ReflogError::Refusal(other.to_string()),
    })
}

/// Why a branch was not created from a reflog entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReflogError {
    /// No commit with that id is in the repository: the object was pruned or
    /// expired, or it is not a commit at all.
    Missing(CommitHash),
    /// The name or the state of the repository refused it, before Git ran: the
    /// sentence is shown as it is.
    Refusal(String),
    /// Anything Git failed at.
    Git(GitFailure),
}

impl fmt::Display for ReflogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(oid) => write!(
                formatter,
                "The commit {oid} is no longer in this repository, so there is nothing to point a \
                 branch at"
            ),
            Self::Refusal(reason) => write!(formatter, "{reason}"),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for ReflogError {}

impl From<GitFailure> for ReflogError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Reads what `git log -g` printed: five NUL-separated fields per entry, and a
/// record with fewer is an error rather than an entry with a made-up field.
fn entries_from(stdout: &[u8]) -> Result<Vec<ReflogEntry>, GitFailure> {
    let mut entries = Vec::new();
    for record in stdout
        .split(|byte| *byte == b'\n')
        .filter(|record| !record.is_empty())
    {
        let fields: Vec<&[u8]> = record.splitn(5, |byte| *byte == 0).collect();
        let Some([oid, short, selector, description, time]) = fields.first_chunk::<5>() else {
            return Err(GitFailure::new(
                REFLOG_COMMAND,
                format!(
                    "Git printed a reflog record with {} fields instead of 5",
                    fields.len()
                ),
            ));
        };
        entries.push(ReflogEntry {
            oid: full_oid(REFLOG_COMMAND, &lossy(oid))?,
            short: lossy(short),
            selector: lossy(selector),
            description: lossy(description),
            time: lossy(time),
            present: true,
            lost: false,
        });
    }
    Ok(entries)
}

/// Which of the commits `entries` name are still in the repository, asked of one
/// `git cat-file --batch-check` for all of them: a missing object, and an object
/// that is not a commit, both answer `missing`, and that is what `present` is
/// set from.
fn present_objects(root: &Path, entries: &[ReflogEntry]) -> Result<HashSet<String>, GitFailure> {
    let mut input = Vec::new();
    for entry in entries {
        input.extend_from_slice(entry.oid.0.as_bytes());
        input.extend_from_slice(b"^{commit}\n");
    }
    let output = run_git(root, ["cat-file", "--batch-check"], &[0], &input)?;
    let mut present = HashSet::new();
    for record in output.stdout.split(|byte| *byte == b'\n') {
        if record.is_empty() {
            continue;
        }
        // `<oid> commit <size>` for an object that is there, and the name asked
        // for followed by `missing` for one that is not.
        let mut fields = record.split(|byte| *byte == b' ');
        let name = fields.next().unwrap_or_default();
        if fields.next() != Some(b"missing") && is_full_oid(&lossy(name)) {
            present.insert(lossy(name));
        }
    }
    Ok(present)
}

/// Which of the commits `entries` name no ref reaches, asked of one
/// `git rev-list --not --all --stdin`: it prints the commits of its input that
/// are reachable from no ref at all. An object that is gone cannot be handed to
/// it — Git would fail on the whole list — so those are left out and count as
/// lost where they are read.
fn lost_commits(
    root: &Path,
    entries: &[ReflogEntry],
    present: &HashSet<String>,
) -> Result<HashSet<String>, GitFailure> {
    let mut input = Vec::new();
    for entry in entries {
        if present.contains(&entry.oid.0) {
            input.extend_from_slice(entry.oid.0.as_bytes());
            input.push(b'\n');
        }
    }
    if input.is_empty() {
        return Ok(HashSet::new());
    }
    let output = run_git(
        root,
        ["rev-list", "--not", "--all", "--stdin"],
        &[0],
        &input,
    )?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|oid| is_full_oid(oid))
        .map(str::to_string)
        .collect())
}

/// The commit `HEAD` names, `None` while the current branch is unborn — a
/// repository with no commit has no reflog to walk.
fn head(root: &Path) -> Result<Option<CommitHash>, GitFailure> {
    optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?
        .map(|oid| full_oid(HEAD_COMMAND, &oid))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIME: &str = "2026-12-26 15:49:28 +0800";

    fn record(oid: &str, short: &str, selector: &str, description: &str) -> String {
        format!("{oid}\0{short}\0{selector}\0{description}\0{TIME}\n")
    }

    #[test]
    fn a_record_splits_into_its_five_fields() {
        let oid = "a".repeat(40);
        let stdout = format!(
            "{}{}",
            record(&oid, "a1b2c3d", "HEAD@{0}", "reset: moving to a1b2c3d"),
            record(&oid, "a1b2c3d", "HEAD@{1}", "commit: second")
        );
        let entries = entries_from(stdout.as_bytes()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].oid.0, oid);
        assert_eq!(entries[0].short, "a1b2c3d");
        assert_eq!(entries[0].selector, "HEAD@{0}");
        assert_eq!(entries[0].description, "reset: moving to a1b2c3d");
        assert_eq!(entries[0].time, TIME);
        // Nothing is known about the objects yet: the readings come separately.
        assert_eq!((entries[0].present, entries[0].lost), (true, false));
        // The same commit twice is two entries, since Git wrote two lines.
        assert_eq!(entries[1].oid, entries[0].oid);
        assert_eq!(entries[1].selector, "HEAD@{1}");
        assert!(entries_from(b"").unwrap().is_empty());
    }

    #[test]
    fn a_record_with_too_few_fields_is_an_error() {
        let stdout = format!("{}\0a1b2c3d\0HEAD@{{0}}\n", "a".repeat(40));
        let found = entries_from(stdout.as_bytes()).unwrap_err();
        assert_eq!(
            found.to_string(),
            format!("{REFLOG_COMMAND}: Git printed a reflog record with 3 fields instead of 5")
        );
        // An id that is not a complete one is not an entry either.
        let stdout = "abc\0a\0HEAD@{0}\0x\0y\n";
        assert!(entries_from(stdout.as_bytes()).is_err());
    }

    #[test]
    fn batch_check_answers_missing_for_an_object_that_is_gone() {
        // The parsing `present_objects` does, on what Git prints.
        let stdout = format!(
            "{} commit 169\n{}^{{commit}} missing\n",
            "a".repeat(40),
            "b".repeat(40)
        );
        let mut present = HashSet::new();
        for record in stdout.as_bytes().split(|byte| *byte == b'\n') {
            if record.is_empty() {
                continue;
            }
            let mut fields = record.split(|byte| *byte == b' ');
            let name = fields.next().unwrap_or_default();
            if fields.next() != Some(b"missing") && is_full_oid(&lossy(name)) {
                present.insert(lossy(name));
            }
        }
        assert_eq!(present, HashSet::from(["a".repeat(40)]));
    }

    #[test]
    fn the_limit_is_capped_and_never_below_one() {
        assert_eq!(0usize.clamp(1, MAX_REFLOG), 1);
        assert_eq!(usize::MAX.clamp(1, MAX_REFLOG), MAX_REFLOG);
        assert_eq!(5usize.clamp(1, MAX_REFLOG), 5);
    }

    #[test]
    fn errors_are_one_sentence_each() {
        let oid = CommitHash("a".repeat(40));
        assert_eq!(
            ReflogError::Missing(oid.clone()).to_string(),
            format!(
                "The commit {oid} is no longer in this repository, so there is nothing to point a \
                 branch at"
            )
        );
        assert_eq!(
            ReflogError::Refusal("\"main\" already exists".into()).to_string(),
            "\"main\" already exists"
        );
        // The `Display` of `GitFailure` is `<command>: <stderr>` on one line.
        let failure: ReflogError = GitFailure::new("git rev-list --not --all --stdin", "x").into();
        assert_eq!(failure.to_string(), "git rev-list --not --all --stdin: x");
        assert!(std::error::Error::source(&failure).is_none());
    }
}
