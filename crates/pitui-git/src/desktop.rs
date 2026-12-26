//! Git boundary for the GPUI desktop client, read-only unless the client calls
//! [`writes`] or [`commit`].
//!
//! Unlike the ECS executor in the crate root this is a plain call API: [`refs`]
//! and [`status`] read the sidebar and toolbar state, [`history`] walks one
//! page of a chain anchored on fixed starting points, [`snapshot`] gathers all
//! of them for a first load, [`scoped_snapshot`] does the same for a chain the
//! caller chose the starting points of, and [`details`] lazily loads a single
//! commit. All of them only ever run read-only Git plumbing. [`discovery`]
//! resolves repository and worktree identity before anything is loaded, and the
//! modules that change anything are [`writes`], through [`writes::write`]
//! alone, [`commit`], which creates commits, [`discard`], [`patch_io`] and
//! [`ref_ops`], which move refs and the worktree. [`ongoing`] reads what Git
//! has in progress — a merge, a rebase, a cherry-pick, a revert, `git am` or
//! a bisect started anywhere — and continues, skips or aborts it on request.
//! [`remote_ops`] lists, tests, adds and removes remotes and runs fetch,
//! clone and prune; [`sync_ops`] pushes, pulls and fast-forwards;
//! [`merge_ops`] merges and rebases and settles conflicts; [`pick_ops`]
//! cherry-picks and reverts; [`reset_ops`] resets with a backup ref;
//! [`reflog_ops`] reads where `HEAD` has been; [`history_ops`] lists the
//! commits behind one file, one directory or one range of lines; and
//! [`blame_ops`] names the commit behind each line of a file; [`stats_ops`]
//! counts commits by author, time and directory; and [`benchmark`] builds a
//! repository of a fixed shape and times the reads above on it.

pub mod benchmark;
pub mod bisect_ops;
pub mod blame_ops;
pub mod blob;
pub mod commit;
pub mod discard;
pub mod discovery;
pub mod history_ops;
pub mod init;
pub mod merge_ops;
pub mod ongoing;
pub mod patch;
pub mod patch_io;
pub mod pick_ops;
pub mod ref_ops;
pub mod reflog_ops;
pub mod remote_ops;
pub mod reset_ops;
pub mod scan;
pub mod search;
pub mod select;
pub mod stash_ops;
pub mod stats_ops;
pub mod summary;
pub mod sync_ops;
pub mod todo_ops;
pub mod writes;

pub use benchmark::{Built, Environment, Fixture, Report, Sample, build, json, markdown, measure};
pub use blame_ops::{
    Blame, BlameCommit, BlameError, BlameLine, BlameRequest, MAX_BLAME_BYTES, blame, parent,
};
pub use commit::{
    CommitBlock, CommitContext, CommitError, CommitFailure, CommitHead, CommitReport,
    CommitRequest, SigningConfig, commit, commit_context,
};
pub use history_ops::{
    FileHistory, FileHistoryEntry, HistoryError, HistoryRequest, HunkRange, LineHistory,
    LineHistoryEntry, LineHistoryError, LineHistoryRequest, MAX_HISTORY_ENTRIES, MAX_HISTORY_PATHS,
    file_history, line_history,
};
pub use init::{InitError, InitOptions, InitReport, init};
pub use ongoing::{
    Action, ActionError, Commit, Conflict, ConflictKind, Ongoing, Operation, Progress, Rebase,
    Version, conflicts, execute, probe,
};
pub use patch::{
    MAX_PATCH_BYTES, PatchContext, PatchOptions, PatchText, file_sizes, patch, patch_with_limit,
    untracked, untracked_patch,
};
pub use ref_ops::{
    BranchState, Changes, Deletion, RefError, Restore, Start, SwitchError, SwitchReport,
    SwitchTarget, TagDetails, Track, Which, branch_exists, branch_states, check_name,
    create_branch, create_tag, delete_branches, delete_tags, rename_branch, set_upstream, switch,
    tag_details, tag_exists, unset_upstream,
};
pub use scan::{
    SKIPPED_DIRECTORY_NAMES, ScanError, ScanHit, ScanHitKind, ScanLimits, ScanOutcome, scan,
};
pub use stash_ops::{
    ApplyOutcome, PopReport, SaveOutcome, Stash, StashDetails, StashError, StashOptions, apply,
    list, pop, rename, save,
};
pub use stats_ops::{
    AuthorCount, DirectoryHeat, MonthCount, Stats, StatsError, StatsRequest, StatsScope, stats,
};
pub use summary::{
    MAX_BRANCHES, MAX_README_BYTES, MAX_TAGS, Readme, RemoteKind, RemoteSummary, RepoSummary,
    SummaryBranch, SummaryCommit, SummaryTag, Upstream, summary,
};
pub use writes::{
    IGNORE_TEMPLATES, IgnoreRule, IgnoreTemplate, StatusOptions, UntrackedMode, WriteReport,
    WriteRequest, check_paths, escape_ignore_literal, ignore_rule, status_with, write,
};

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::AtomicBool,
    thread,
    time::Duration,
};

use pitui_core::{Branch, CommitHash, GitPath, Tag, WorkingTreeChange};

use crate::{GitFailure, display_command, parser};

/// Largest Git stdout we keep for a single call; a larger response is an error
/// rather than an unbounded allocation.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// stderr is only ever reported as a failure reason, so longer output is cut.
const MAX_STDERR_BYTES: usize = 64 * 1024;

/// How often a Git running under a cancel flag is asked whether it exited or
/// is to be stopped.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// Starting points one history chain may name; a longer list is reported
/// instead of handed to Git as a megabyte of input.
pub const MAX_TIPS: usize = 20_000;

/// Environment that would silently point Git at a repository other than the
/// worktree the caller asked for.
const REPOSITORY_ENV: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

const BRANCH_FORMAT: &str = "--format=%(refname)%00%(refname:short)%00%(objectname)%00%(objectname:short)%00%(committerdate:iso8601-strict)%00%(subject)%00%(HEAD)";
/// Ref, name, object id and short id, then five fields describing the commit
/// the tag points at: peeled id, short peeled id, date, subject and whether
/// the tag is annotated. A lightweight tag repeats its own id.
const TAG_FORMAT: &str = "--format=%(refname)%00%(refname:short)%00%(objectname)%00%(objectname:short)%00%(if)%(*objectname)%(then)%(*objectname)%00%(*objectname:short)%00%(*committerdate:iso8601-strict)%00%(*subject)%00annotated%(else)%(objectname)%00%(objectname:short)%00%(committerdate:iso8601-strict)%00%(subject)%00lightweight%(end)";

/// How [`stash_entries`] names itself in a failure.
const STASH_LIST_COMMAND: &str = "git stash list --format=%H";

/// `%aN`/`%cN` merge `.mailmap` aliases, so one person keeps one name; `%b` is
/// the message below the subject, which a commit without a body leaves empty.
const HISTORY_FORMAT: &str =
    "--format=%H%x00%P%x00%aN%x00%aE%x00%aI%x00%cN%x00%cE%x00%cI%x00%s%x00%b%x00%D";

/// Fields per history record in [`HISTORY_FORMAT`], each one NUL-terminated.
const HISTORY_FIELDS: usize = 11;

/// Details record: the identity fields above, then the whole message `%B`.
const DETAILS_FORMAT: &str =
    "--format=format:%H%x00%P%x00%aN%x00%aE%x00%aI%x00%cN%x00%cE%x00%cI%x00%B";
const DETAILS_FIELDS: usize = 9;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    /// Physical worktree root as Git reports it; every later call runs here.
    pub root: PathBuf,
    /// Short branch name, `None` while `HEAD` is detached.
    pub branch: Option<String>,
    /// Full object id of `HEAD`, `None` while the current branch is unborn.
    pub head: Option<CommitHash>,
    pub branches: Vec<Branch>,
    pub tags: Vec<Tag>,
    /// Local branches with their upstream state, as the sidebar and toolbar show them.
    pub upstreams: Vec<BranchState>,
    /// Newest first, at most `limit` rows.
    pub history: Vec<HistoryRow>,
    /// Object ids of the starting points [`history`] walked, as [`tips`] lists
    /// them; later pages of the same chain pass the same list so their order
    /// cannot shift, even when a ref moves in the meantime.
    pub tips: Vec<String>,
    pub changes: Vec<WorkingTreeChange>,
    /// History was truncated to the requested `limit`.
    pub has_more: bool,
    /// `user.email` of the repository's configuration, when set; commits by
    /// that author are the user's own.
    pub user_email: Option<String>,
}

/// The refs of a worktree as the sidebar lists them, plus the `HEAD` and stash
/// ids the history chain starts from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refs {
    /// Short branch name, `None` while `HEAD` is detached.
    pub branch: Option<String>,
    /// Full object id of `HEAD`, `None` while the current branch is unborn.
    pub head: Option<CommitHash>,
    pub branches: Vec<Branch>,
    pub tags: Vec<Tag>,
    /// Local branches with their upstream state, as the sidebar and toolbar show them.
    pub upstreams: Vec<BranchState>,
    /// The stash tip, when at least one entry exists.
    pub stash: Option<CommitHash>,
    /// Every stash entry, newest first: the walk over the history starts from
    /// each, since no entry is reachable from another.
    pub stashes: Vec<CommitHash>,
    /// `user.email` of the repository's configuration, when set.
    pub user_email: Option<String>,
}

/// One page of a history chain.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryPage {
    /// Newest first, at most `limit` rows.
    pub rows: Vec<HistoryRow>,
    /// The chain holds more rows after this page.
    pub has_more: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryRow {
    pub oid: CommitHash,
    /// Empty for a root commit, in Git's parent order.
    pub parents: Vec<CommitHash>,
    /// Author name with `.mailmap` aliases merged.
    pub author: String,
    pub author_email: String,
    /// Author date in strict ISO 8601.
    pub date: String,
    /// Committer name with `.mailmap` aliases merged.
    pub committer: String,
    pub committer_email: String,
    /// Committer date in strict ISO 8601.
    pub committer_date: String,
    pub subject: String,
    /// The message below the subject; empty when the commit has none.
    pub body: String,
    /// Ref names pointing at the commit, empty when undecorated.
    pub decorations: String,
}

impl HistoryRow {
    /// Whether the message says anything beyond its subject.
    pub fn has_body(&self) -> bool {
        !self.body.trim().is_empty()
    }
}

/// How one file differs between the two ends of a comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Copied,
    Deleted,
    Modified,
    Renamed,
    /// Type change, for example a file that became a symlink.
    TypeChanged,
    /// Both sides of a merge left the path conflicted.
    Unmerged,
    /// A file an ignore rule hides from status, listed only when the client
    /// asks for ignored files.
    Ignored,
    /// A status letter this client does not know; shown rather than dropped.
    Unknown,
}

impl ChangeKind {
    pub fn letter(self) -> char {
        match self {
            Self::Added => 'A',
            Self::Copied => 'C',
            Self::Deleted => 'D',
            Self::Modified => 'M',
            Self::Renamed => 'R',
            Self::TypeChanged => 'T',
            Self::Unmerged => 'U',
            Self::Ignored => '!',
            Self::Unknown => '?',
        }
    }

    fn parse(letter: u8) -> Self {
        match letter {
            b'A' => Self::Added,
            b'C' => Self::Copied,
            b'D' => Self::Deleted,
            b'M' => Self::Modified,
            b'R' => Self::Renamed,
            b'T' => Self::TypeChanged,
            b'U' => Self::Unmerged,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileChange {
    pub kind: ChangeKind,
    pub path: GitPath,
    /// The path a rename or copy started from.
    pub old_path: Option<GitPath>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Details {
    pub oid: CommitHash,
    /// Whole commit message, subject plus body.
    pub message: String,
    /// Author name and email with `.mailmap` aliases merged.
    pub author: String,
    pub author_email: String,
    /// Author date in strict ISO 8601.
    pub author_date: String,
    pub committer: String,
    pub committer_email: String,
    pub committer_date: String,
    /// Every parent in Git's order; empty for a root commit.
    pub parents: Vec<CommitHash>,
    /// Files changed against parent `parent`, or against an empty tree for a
    /// root commit; renames detected.
    pub files: Vec<FileChange>,
    /// The parent `files` were diffed against; `0` for a root commit.
    pub parent: usize,
}

/// Collects the complete read-only state of the worktree that contains `cwd`,
/// with its history walked from every branch, tag, the stash and `HEAD`.
///
/// `first_parent` lets that chain follow only the first parent of every commit,
/// the same reading mode [`scoped_snapshot`] offers for a scoped chain: a merge
/// no longer brings in the commits of the branch it closed, while a branch that
/// still exists remains a starting point of its own. The flag also reaches the
/// walk over every ref that [`history`] falls back to when there is no single
/// starting point.
pub fn snapshot(cwd: &Path, first_parent: bool, limit: usize) -> Result<Snapshot, GitFailure> {
    snapshot_with(cwd, first_parent, limit, &StatusOptions::default())
}

/// Same as [`snapshot`], with the working-tree changes read under `status`:
/// the client's choice of hidden untracked files or listed ignored ones
/// reaches every load and refresh.
pub fn snapshot_with(
    cwd: &Path,
    first_parent: bool,
    limit: usize,
    status: &StatusOptions,
) -> Result<Snapshot, GitFailure> {
    let root = worktree_root(cwd)?;
    let refs = refs(&root)?;
    let changes = status_with(&root, status)?;
    let starting_points = tips(&refs);
    let page = history(&root, &starting_points, first_parent, 0, limit)?;

    Ok(assemble(root, refs, changes, &starting_points, page))
}

/// Collects the same state as [`snapshot`] for the worktree that contains
/// `cwd`, but walks the history only from the caller's `tips`, for example the
/// name of the one branch being viewed. No tips means no history at all.
pub fn scoped_snapshot(
    cwd: &Path,
    tips: &[String],
    first_parent: bool,
    limit: usize,
) -> Result<Snapshot, GitFailure> {
    scoped_snapshot_with(cwd, tips, first_parent, limit, &StatusOptions::default())
}

/// [`scoped_snapshot`] with the working-tree changes read under `status`.
pub fn scoped_snapshot_with(
    cwd: &Path,
    tips: &[String],
    first_parent: bool,
    limit: usize,
    status: &StatusOptions,
) -> Result<Snapshot, GitFailure> {
    validate_tips(tips)?;
    let root = worktree_root(cwd)?;
    let refs = refs(&root)?;
    let changes = status_with(&root, status)?;
    let page = if tips.is_empty() {
        HistoryPage {
            rows: Vec::new(),
            has_more: false,
        }
    } else {
        history(&root, tips, first_parent, 0, limit)?
    };

    Ok(assemble(root, refs, changes, tips, page))
}

fn assemble(
    root: PathBuf,
    refs: Refs,
    changes: Vec<WorkingTreeChange>,
    tips: &[String],
    page: HistoryPage,
) -> Snapshot {
    Snapshot {
        root,
        branch: refs.branch,
        head: refs.head,
        branches: refs.branches,
        tags: refs.tags,
        upstreams: refs.upstreams,
        history: page.rows,
        tips: tips.to_vec(),
        changes,
        has_more: page.has_more,
        user_email: refs.user_email,
    }
}

/// Reads the refs of the worktree at `root` as the sidebar lists them.
pub fn refs(root: &Path) -> Result<Refs, GitFailure> {
    let branch = optional(root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    let head = optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])?
        .map(|oid| full_oid("git rev-parse --verify --quiet HEAD", &oid))
        .transpose()?;
    let branches = run(
        root,
        ["for-each-ref", BRANCH_FORMAT, "refs/heads", "refs/remotes"],
    )?;
    let tags = run(root, ["for-each-ref", TAG_FORMAT, "refs/tags"])?;
    let stash = optional(root, ["rev-parse", "--verify", "--quiet", "refs/stash"])?
        .map(|oid| full_oid("git rev-parse --verify --quiet refs/stash", &oid))
        .transpose()?;
    let stashes = stash_entries(root)?;
    let user_email =
        optional(root, ["config", "--get", "user.email"])?.filter(|email| !email.is_empty());

    Ok(Refs {
        branch,
        head,
        branches: parser::parse_branches(&branches.stdout),
        tags: parse_tags(&tags.stdout),
        upstreams: ref_ops::branch_states(root)?,
        stash,
        stashes,
        user_email,
    })
}

/// The commit of every stash entry, newest first, one per line of
/// `git stash list --format=%H`.
fn stash_entries(root: &Path) -> Result<Vec<CommitHash>, GitFailure> {
    let output = run(root, ["stash", "list", "--no-color", "--format=%H"])?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| full_oid(STASH_LIST_COMMAND, line))
        .collect()
}

/// Lists the working-tree changes of the worktree at `root`, untracked files
/// included: the default of [`status_with`], which also hides untracked files
/// or lists ignored ones on request.
pub fn status(root: &Path) -> Result<Vec<WorkingTreeChange>, GitFailure> {
    status_with(root, &StatusOptions::default())
}

/// The starting points of the history chain of `refs`: the commit every branch
/// and every tag points at, every stash entry and `HEAD`, each as a full object
/// id and listed once. Ids rather than ref names, because a ref moves with the
/// next commit while later pages of a chain must continue where its first page
/// ended.
pub fn tips(refs: &Refs) -> Vec<String> {
    let mut seen = HashSet::new();
    refs.branches
        .iter()
        .map(|branch| &branch.head.0)
        .chain(refs.tags.iter().map(|tag| &tag.target.0))
        .chain(refs.stashes.iter().map(|stash| &stash.0))
        .chain(refs.head.iter().map(|head| &head.0))
        .filter(|oid| seen.insert(*oid))
        .cloned()
        .collect()
}

/// Walks one page of the history chain that starts at `tips`, newest first.
///
/// Each tip is a full ref name or a full object id; anything else, and a list
/// longer than [`MAX_TIPS`], is rejected before Git runs so free text can never
/// reach Git as a revision. No tips walks every ref instead, which keeps an
/// empty repository loadable. Rows `skip..skip + limit` come back in Git's
/// topological order, with one extra row requested to learn whether the chain
/// continues.
pub fn history(
    root: &Path,
    tips: &[String],
    first_parent: bool,
    skip: usize,
    limit: usize,
) -> Result<HistoryPage, GitFailure> {
    validate_tips(tips)?;
    let mut args = vec![OsString::from("log")];
    let mut input = Vec::new();
    if tips.is_empty() {
        args.push(OsString::from("--all"));
    } else {
        args.push(OsString::from("--stdin"));
        for tip in tips {
            input.extend_from_slice(tip.as_bytes());
            input.push(b'\n');
        }
    }
    args.push(OsString::from("--topo-order"));
    if first_parent {
        args.push(OsString::from("--first-parent"));
    }
    args.push(OsString::from(format!("--skip={skip}")));
    args.push(OsString::from(format!(
        "--max-count={}",
        limit.saturating_add(1)
    )));
    args.extend([
        // Explicit values keep `log.decorate`, `notes.displayRef` and
        // `log.showSignature` in the repository config from changing the output.
        OsString::from("--decorate=short"),
        OsString::from("--no-notes"),
        OsString::from("--no-show-signature"),
        OsString::from("--no-color"),
        OsString::from("-z"),
        OsString::from(HISTORY_FORMAT),
    ]);

    let shown = display_command(&args);
    let output = run_git(root, args, &[0], &input)?;
    let mut rows = parse_history(&shown, &output.stdout)?;
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    Ok(HistoryPage { rows, has_more })
}

/// Refuses a starting point list before any Git process is spawned.
fn validate_tips(tips: &[String]) -> Result<(), GitFailure> {
    if tips.len() > MAX_TIPS {
        return Err(GitFailure::new(
            "git log",
            format!(
                "A history chain may start from at most {MAX_TIPS} commits; no revision was run"
            ),
        ));
    }
    for tip in tips {
        if !is_tip(tip) {
            return Err(GitFailure::new(
                "git log",
                format!(
                    "{tip:?} is neither a full ref name nor a full commit id; no revision was run"
                ),
            ));
        }
    }
    Ok(())
}

/// A starting point is a full ref name or a complete object id and nothing
/// else, so it can never be read as a revision option, a range or a path. The
/// byte and sequence checks mirror what Git forbids in a ref name, so `refs/`
/// alone cannot smuggle in `^`, `..` or an `@{n}` reflog suffix.
fn is_tip(tip: &str) -> bool {
    if !tip.starts_with("refs/") {
        return is_full_oid(tip);
    }
    !tip.contains("..")
        && !tip.contains("@{")
        && !tip
            .bytes()
            .any(|byte| byte.is_ascii_control() || b" ~^:?*[\\".contains(&byte))
}

/// Splits `for-each-ref` tag output into [`Tag`] rows in Git's ref name order.
/// A line without all nine fields is skipped instead of shifting every later
/// row onto the wrong fields.
fn parse_tags(bytes: &[u8]) -> Vec<Tag> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let fields = line.split('\0').collect::<Vec<_>>();
            let [
                full_ref,
                name,
                _,
                _,
                target,
                short_target,
                date,
                subject,
                kind,
            ] = fields.as_slice()
            else {
                return None;
            };
            Some(Tag {
                name: (*name).to_string(),
                full_ref: (*full_ref).to_string(),
                target: CommitHash((*target).to_string()),
                short_target: (*short_target).to_string(),
                date: (*date).to_string(),
                subject: (*subject).to_string(),
                is_annotated: *kind == "annotated",
            })
        })
        .collect()
}

/// Loads the message, the people and dates, every parent and the files a
/// single commit inside `root` changed against parent `parent` (numbered from
/// `0`), or against an empty tree for a root commit.
pub fn details(root: &Path, oid: &CommitHash, parent: usize) -> Result<Details, GitFailure> {
    let shown = "git show --no-patch --format=format:<details> <commit>";
    let oid = full_oid(shown, &oid.0)?;
    // The `^{commit}` suffix keeps a blob or tree object id from being read as
    // file contents instead of a commit.
    let commit = OsString::from(format!("{}^{{commit}}", oid.0));
    let message_output = run(
        root,
        [
            OsString::from("show"),
            OsString::from("--no-patch"),
            // Unlike the bare `--format=`, the `format:` spelling makes Git
            // append no record terminator, so stdout is exactly the record.
            OsString::from(DETAILS_FORMAT),
            // Notes would otherwise be appended to the message we report.
            OsString::from("--no-notes"),
            OsString::from("--no-show-signature"),
            OsString::from("--no-color"),
            commit.clone(),
        ],
    )?;
    let record = &message_output.stdout;
    let split: Vec<&[u8]> = record.splitn(DETAILS_FIELDS, |byte| *byte == 0).collect();
    let Some(fields) = split.first_chunk::<DETAILS_FIELDS>() else {
        return Err(GitFailure::new(
            shown,
            "Git details output held fewer fields than expected",
        ));
    };
    let mut parents = Vec::new();
    for parent in fields[1]
        .split(|byte| *byte == b' ')
        .filter(|parent| !parent.is_empty())
    {
        parents.push(full_oid(shown, &lossy(parent))?);
    }
    // A parent number past the last one means the last parent there is.
    let parent = if parents.is_empty() {
        0
    } else {
        parent.min(parents.len() - 1)
    };
    let mut diff_args = vec![
        OsString::from("diff-tree"),
        OsString::from("--no-commit-id"),
        OsString::from("--name-status"),
        OsString::from("-r"),
        // Renames show as one entry with both paths instead of a paired
        // deletion and addition.
        OsString::from("-M"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from("-z"),
    ];
    match parents.get(parent) {
        Some(base) => {
            diff_args.push(OsString::from(base.0.clone()));
            diff_args.push(commit);
        }
        // A root commit is compared with an empty tree.
        None => {
            diff_args.insert(1, OsString::from("--root"));
            diff_args.push(commit);
        }
    }
    let files_output = run_git(root, diff_args, &[0], &[])?;

    Ok(Details {
        oid: full_oid(shown, &lossy(fields[0]))?,
        // Git adds no record terminator here, so this only drops the newline
        // that ends the commit object's message; whitespace the author left at
        // the end of the message is part of it.
        message: line(fields[8]),
        author: lossy(fields[2]),
        author_email: lossy(fields[3]),
        author_date: lossy(fields[4]),
        committer: lossy(fields[5]),
        committer_email: lossy(fields[6]),
        committer_date: lossy(fields[7]),
        parents,
        files: parse_file_changes(&files_output.stdout),
        parent,
    })
}

/// One end of a comparison. `Index` is the staged state and `Worktree` the
/// files on disk; `EmptyTree` is what a root commit is compared against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffEnd {
    EmptyTree,
    Commit(CommitHash),
    Index,
    Worktree,
    /// Entry `n` of the stash list, `0` being the newest.
    Stash(u32),
}

/// The files that differ between two ends, with the kind of change and the
/// paths a rename connects.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Comparison {
    pub base: DiffEnd,
    pub target: DiffEnd,
    pub files: Vec<FileChange>,
}

/// Lists how each file differs from `base` to `target` inside `root`. The
/// working tree and the index can only be the target, except for the index
/// against the working tree; every other combination is refused before Git
/// runs. Rename detection matches [`details`].
pub fn compare(root: &Path, base: &DiffEnd, target: &DiffEnd) -> Result<Comparison, GitFailure> {
    let shown = "git diff --name-status <base> <target>";
    if matches!(base, DiffEnd::Worktree)
        || matches!((base, target), (DiffEnd::Index, DiffEnd::Index))
    {
        return Err(GitFailure::new(
            shown,
            format!("{base:?} cannot be the left end of a comparison against {target:?}"),
        ));
    }
    let mut args = vec![
        OsString::from("diff"),
        OsString::from("--name-status"),
        OsString::from("-M"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from("-z"),
    ];
    if *target == DiffEnd::Index {
        args.push(OsString::from("--cached"));
    }
    if *base == DiffEnd::EmptyTree {
        args.push(empty_tree(root)?);
    } else if let Some(revision) = revision(base) {
        args.push(revision);
    }
    if let Some(revision) = revision(target) {
        args.push(revision);
    }
    let output = run_git(root, args, &[0], &[])?;
    Ok(Comparison {
        base: base.clone(),
        target: target.clone(),
        files: parse_file_changes(&output.stdout),
    })
}

/// The revision Git compares for an end that is a commit; the index and the
/// working tree are named by flags instead.
fn revision(end: &DiffEnd) -> Option<OsString> {
    match end {
        DiffEnd::Commit(oid) => Some(OsString::from(oid.0.clone())),
        DiffEnd::Stash(index) => Some(OsString::from(format!("refs/stash@{{{index}}}"))),
        DiffEnd::EmptyTree | DiffEnd::Index | DiffEnd::Worktree => None,
    }
}

/// The object id of the tree with no entries, read from Git so it is right
/// for SHA-1 and SHA-256 repositories alike.
fn empty_tree(root: &Path) -> Result<OsString, GitFailure> {
    let output = run_git(root, ["mktree"], &[0], &[])?;
    let oid = strip_newline(&output.stdout);
    if !is_full_oid(&lossy(oid)) {
        return Err(GitFailure::new(
            "git mktree",
            "Git returned something other than the empty tree id",
        ));
    }
    Ok(OsString::from(lossy(oid)))
}

/// Splits `-z` `--name-status` output. A status letter is followed by one
/// path, or by the old and the new path of a rename or copy.
fn parse_file_changes(bytes: &[u8]) -> Vec<FileChange> {
    let fields: Vec<&[u8]> = bytes
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .collect();
    let mut changes = Vec::new();
    let mut cursor = 0;
    while cursor < fields.len() {
        let status = fields[cursor];
        let Some((&letter, _score)) = status.split_first() else {
            break;
        };
        let kind = ChangeKind::parse(letter);
        let renamed = matches!(kind, ChangeKind::Renamed | ChangeKind::Copied);
        let paths = if renamed { 2 } else { 1 };
        let Some(slice) = fields.get(cursor + 1..cursor + 1 + paths) else {
            break;
        };
        changes.push(FileChange {
            kind,
            path: GitPath::from_bytes(slice[paths - 1].to_vec()),
            old_path: renamed.then(|| GitPath::from_bytes(slice[0].to_vec())),
        });
        cursor += 1 + paths;
    }
    changes
}

fn worktree_root(cwd: &Path) -> Result<PathBuf, GitFailure> {
    let output = run(cwd, ["rev-parse", "--show-toplevel"])?;
    let root = strip_newline(&output.stdout);
    if root.is_empty() {
        return Err(GitFailure::new(
            "git rev-parse --show-toplevel",
            "Git returned an empty repository root",
        ));
    }
    Ok(path_from_bytes(root))
}

/// Splits `-z` log output into fixed eleven-field records. NUL never occurs inside
/// a field, so no byte of a subject can break a record, and any structural
/// surprise is an error instead of a silently missing commit.
fn parse_history(command: &str, bytes: &[u8]) -> Result<Vec<HistoryRow>, GitFailure> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = bytes.strip_suffix(b"\0") else {
        return Err(GitFailure::new(
            command,
            "Git history output did not end with a NUL terminator",
        ));
    };
    let fields = body.split(|byte| *byte == 0).collect::<Vec<_>>();
    if !fields.len().is_multiple_of(HISTORY_FIELDS) {
        return Err(GitFailure::new(
            command,
            format!(
                "Git history output held {} fields instead of a multiple of {HISTORY_FIELDS}",
                fields.len()
            ),
        ));
    }
    fields
        .as_chunks::<HISTORY_FIELDS>()
        .0
        .iter()
        .map(|fields| history_row(command, fields))
        .collect()
}

fn history_row(command: &str, fields: &[&[u8]; HISTORY_FIELDS]) -> Result<HistoryRow, GitFailure> {
    let mut parents = Vec::new();
    for parent in fields[1]
        .split(|byte| *byte == b' ')
        .filter(|parent| !parent.is_empty())
    {
        parents.push(full_oid(command, &lossy(parent))?);
    }
    Ok(HistoryRow {
        oid: full_oid(command, &lossy(fields[0]))?,
        parents,
        author: lossy(fields[2]),
        author_email: lossy(fields[3]),
        date: lossy(fields[4]),
        committer: lossy(fields[5]),
        committer_email: lossy(fields[6]),
        committer_date: lossy(fields[7]),
        subject: lossy(fields[8]),
        // `%b` ends with the newline that separates it from the next record.
        body: lossy(strip_newline(fields[9])),
        decorations: lossy(fields[10]),
    })
}

/// Runs a command whose exit status 1 means "no value" (detached or unborn
/// `HEAD`); every other failure is reported. Empty output counts as no value.
fn optional<I, S>(root: &Path, args: I) -> Result<Option<String>, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = run_git(root, args, &[0, 1], &[])?;
    let value = line(&output.stdout);
    Ok((!value.is_empty()).then_some(value))
}

/// Accepts only complete object ids, so an oid can never be read as a revision
/// option, a range, or a path.
fn full_oid(command: &str, value: &str) -> Result<CommitHash, GitFailure> {
    if is_full_oid(value) {
        return Ok(CommitHash(value.to_string()));
    }
    Err(GitFailure::new(
        command,
        format!("Expected a full 40 or 64 digit commit id, got {value:?}"),
    ))
}

fn is_full_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn strip_newline(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\n").unwrap_or(bytes)
}

fn line(bytes: &[u8]) -> String {
    lossy(strip_newline(bytes))
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(unix)]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

#[cfg(not(unix))]
fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

fn run<I, S>(cwd: &Path, args: I) -> Result<Output, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git(cwd, args, &[0], &[])
}

/// The Git process every call of this module spawns: no repository environment
/// of the caller, hardened against repository hooks, never spawning a console
/// window, and with stdout and stderr piped. Stdin is left to the caller.
/// Git never opens an editor from here: messages come in through `-F` or `-m`,
/// and a `--continue` keeps the message Git prepared, so `GIT_EDITOR` is Git's
/// own no-op editor whatever the caller's environment or configuration says.
fn git_command(cwd: &Path, args: &[OsString]) -> Command {
    let mut command = Command::new("git");
    command
        // `core.fsmonitor` can name a command Git would run inside the
        // repository; a read-only snapshot never needs it.
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(cwd)
        .env("GIT_PAGER", "cat")
        .env("GIT_EDITOR", ":")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in REPOSITORY_ENV {
        command.env_remove(name);
    }
    hide_console(&mut command);
    command
}

/// Like [`git_command`], with `env` set on top of it: an editor a caller
/// supplies goes here, because the `GIT_EDITOR` above names one and a
/// `-c core.editor` would be ignored beneath it.
fn git_command_with_env(cwd: &Path, args: &[OsString], env: &[(&str, &OsStr)]) -> Command {
    let mut command = git_command(cwd, args);
    for (name, value) in env {
        command.env(name, value);
    }
    command
}

/// Ends a Git process started by [`git_command`] that is still running, with
/// everything it started, and waits for it. On Windows the `git` on the `PATH`
/// is usually a launcher that runs the real Git as its child: ending only the
/// launcher leaves Git going — holding its pipes open and, for a clone, writing
/// into a directory the caller believes is gone — so the whole tree is ended.
fn stop_git(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        let pid = child.id().to_string();
        let mut command = Command::new("taskkill");
        command.args(["/F", "/T", "/PID", pid.as_str()]);
        command.stdin(Stdio::null());
        command.stdout(Stdio::null());
        command.stderr(Stdio::null());
        hide_console(&mut command);
        let _ = command.status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Same boundary as the crate-level `run_git`, but isolated from a caller's Git
/// environment, hardened against repository hooks, never spawning a console
/// window, and bounded in memory regardless of what Git prints. `input` is
/// written to Git's stdin; `args` alone is what a failure reports.
fn run_git<I, S>(
    cwd: &Path,
    args: I,
    expected_exit_codes: &[i32],
    input: &[u8],
) -> Result<Output, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    answered(run_git_accepting(
        cwd,
        args,
        Accept::Codes(expected_exit_codes),
        input,
        &[],
        None,
    )?)
}

/// Like [`run_git`] while `cancel` stays clear: a query a client no longer
/// wants is stopped rather than left running. Git is watched while it runs;
/// the moment the flag is set it is ended — with everything it started, see
/// [`stop_git`] — and waited for, and `None` says it was stopped: nothing it
/// had printed counts as an answer, whatever it got to. A flag that is already
/// set when this is called runs nothing.
pub(super) fn run_git_unless<I, S>(
    cwd: &Path,
    args: I,
    expected_exit_codes: &[i32],
    cancel: &AtomicBool,
) -> Result<Option<Output>, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_accepting(
        cwd,
        args,
        Accept::Codes(expected_exit_codes),
        &[],
        &[],
        Some(cancel),
    )
}

/// Like [`run_git`] for a command whose exit status is not the answer.
///
/// Git builds disagree on what a failure that is an outcome exits with: a
/// `git stash push` that made the entry but could not put the working tree
/// back exits 1 on Git 2.54, which folds every result to 0 or 1, and 128 on
/// 2.56, which keeps 1 for conflicts and maps every other failure to the
/// status `die()` uses. So any status means Git ran to the end and the caller
/// reads the repository; only a process that died without one is a failure.
fn run_git_any<I, S>(cwd: &Path, args: I, input: &[u8]) -> Result<Output, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    answered(run_git_accepting(cwd, args, Accept::Any, input, &[], None)?)
}

/// Which exit statuses count as Git having answered.
enum Accept<'a> {
    Codes(&'a [i32]),
    Any,
}

/// Like [`run_git_any`] with environment variables set for the Git process:
/// the editors an interactive rebase runs — `GIT_SEQUENCE_EDITOR` for its todo
/// and `GIT_EDITOR` for the messages it rewrites — are helper scripts the
/// caller wrote, and the latter has to override the `GIT_EDITOR` above.
pub(super) fn run_git_with_env_any<I, S>(
    cwd: &Path,
    args: I,
    input: &[u8],
    env: &[(&str, &OsStr)],
) -> Result<Output, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    answered(run_git_accepting(cwd, args, Accept::Any, input, env, None)?)
}

/// The answer of a Git that had no cancel flag to stop it.
fn answered(answer: Option<Output>) -> Result<Output, GitFailure> {
    answer.ok_or_else(|| GitFailure::new("git", "Git was stopped before it answered"))
}

/// Runs Git and returns its output when it exited with an accepted status, or
/// `None` when `cancel` — watched the whole while — was set: Git is stopped
/// and waited for first, so no pipe of it outlives this call.
fn run_git_accepting<I, S>(
    cwd: &Path,
    args: I,
    accept: Accept<'_>,
    input: &[u8],
    env: &[(&str, &OsStr)],
    cancel: Option<&AtomicBool>,
) -> Result<Option<Output>, GitFailure>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst)) {
        return Ok(None);
    }
    let args = args
        .into_iter()
        .map(|argument| argument.as_ref().to_os_string())
        .collect::<Vec<_>>();
    let mut command = git_command_with_env(cwd, &args, env);
    command.stdin(if input.is_empty() {
        Stdio::null()
    } else {
        Stdio::piped()
    });

    let shown = display_command(&args);
    let mut child = command
        .spawn()
        .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let stdin = child.stdin.take();
    // All pipes are served concurrently so Git never blocks on a full pipe
    // while this thread waits on another one: a long tip list is written at
    // the same time as stdout is drained. The child is always reaped, by the
    // watcher when it is stopped and here otherwise.
    let read = thread::scope(|scope| {
        let stderr_task = scope.spawn(move || read_capped(&mut stderr, MAX_STDERR_BYTES));
        if let Some(mut stdin) = stdin {
            scope.spawn(move || {
                // A failed write only means Git stopped reading, which its
                // exit status reports; dropping the handle closes the pipe so
                // Git sees EOF.
                let _ = stdin.write_all(input);
            });
        }
        if let Some(cancel) = cancel {
            scope.spawn(|| {
                loop {
                    if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                        stop_git(&mut child);
                        return;
                    }
                    match child.try_wait() {
                        // The status stays with the child for the `wait` below.
                        Ok(Some(_)) => return,
                        Ok(None) => {}
                        Err(_) => return,
                    }
                    thread::sleep(CANCEL_POLL);
                }
            });
        }
        let stdout_read = read_capped(&mut stdout, MAX_OUTPUT_BYTES);
        let stderr_read = stderr_task
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("reading Git stderr failed")));
        match (stdout_read, stderr_read) {
            (Ok((stdout, exceeded)), Ok((stderr, _))) => Ok((stdout, exceeded, stderr)),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    });
    let status = child
        .wait()
        .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    let (stdout, exceeded, stderr) =
        read.map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    // A cancel that came in the same breath as Git's exit still counts, as
    // whoever asked to stop is told the query was stopped.
    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst)) {
        return Ok(None);
    }
    if exceeded {
        return Err(GitFailure::new(
            shown,
            format!("Git response exceeded {MAX_OUTPUT_BYTES} bytes"),
        ));
    }
    let accepted = match accept {
        Accept::Codes(codes) => status.code().is_some_and(|code| codes.contains(&code)),
        Accept::Any => status.code().is_some(),
    };
    if accepted {
        Ok(Some(Output {
            status,
            stdout,
            stderr,
        }))
    } else {
        Err(GitFailure::new(
            shown,
            String::from_utf8_lossy(&stderr).trim().to_string(),
        ))
    }
}

/// Reads `reader` to EOF, keeping at most `limit` bytes and reporting whether
/// anything was dropped. The rest is still drained so the writer never blocks.
fn read_capped<R: Read>(reader: &mut R, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    let mut exceeded = false;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok((bytes, exceeded));
        }
        let kept = read.min(limit.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&buffer[..kept]);
        exceeded |= kept < read;
    }
}

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

#[cfg(test)]
mod tests {
    use std::{
        io,
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    use super::run_git_unless;

    /// A server on 127.0.0.1 that accepts Git's `git://` connections and never
    /// answers: a Git talking to it waits until something stops it.
    struct HangingServer {
        url: String,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl HangingServer {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let thread = {
                let stop = Arc::clone(&stop);
                thread::spawn(move || {
                    let mut held = Vec::new();
                    while !stop.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((stream, _)) => held.push(stream),
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(10));
                            }
                            Err(_) => break,
                        }
                    }
                    drop(held);
                })
            };
            Self {
                url: format!("git://127.0.0.1:{port}/none.git"),
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for HangingServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }

    /// Sets `flag` once `later` has passed, from another thread.
    fn cancel_after(flag: &Arc<AtomicBool>, later: Duration) -> thread::JoinHandle<()> {
        let flag = Arc::clone(flag);
        thread::spawn(move || {
            thread::sleep(later);
            flag.store(true, Ordering::SeqCst);
        })
    }

    #[test]
    fn a_cancel_flag_set_beforehand_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // Not a repository: Git would fail, so an answer proves it ran.
        let flag = AtomicBool::new(true);
        let answer = run_git_unless(dir.path(), ["log"], &[0], &flag).unwrap();
        assert!(answer.is_none());
    }

    #[test]
    fn a_git_that_waits_is_stopped_once_the_flag_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let server = HangingServer::start();
        let flag = Arc::new(AtomicBool::new(false));
        let setter = cancel_after(&flag, Duration::from_millis(300));
        let started = Instant::now();
        let answer = run_git_unless(dir.path(), ["ls-remote", &server.url], &[0], &flag).unwrap();
        setter.join().unwrap();
        assert!(answer.is_none(), "Git was stopped, not answered");
        // Far less than Git would have waited on the silent server.
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_git_that_answers_is_returned_while_the_flag_stays_clear() {
        let dir = tempfile::tempdir().unwrap();
        let flag = AtomicBool::new(false);
        let answer = run_git_unless(dir.path(), ["--version"], &[0], &flag)
            .unwrap()
            .expect("Git answered");
        let version = String::from_utf8_lossy(&answer.stdout);
        assert!(version.starts_with("git version"), "{version}");
    }

    #[test]
    fn a_git_that_fails_reports_git_s_words() {
        let dir = tempfile::tempdir().unwrap();
        let flag = AtomicBool::new(false);
        let failure = run_git_unless(dir.path(), ["log"], &[0], &flag).unwrap_err();
        assert!(
            failure.to_string().contains("not a git repository"),
            "{failure}"
        );
    }
}
