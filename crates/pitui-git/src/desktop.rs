//! Read-only Git boundary for the GPUI desktop client.
//!
//! Unlike the ECS executor in the crate root this is a plain call API: [`refs`]
//! and [`status`] read the sidebar and toolbar state, [`history`] walks one
//! page of a chain anchored on fixed starting points, [`snapshot`] gathers all
//! of them for a first load, [`scoped_snapshot`] does the same for a chain the
//! caller chose the starting points of, and [`details`] lazily loads a single
//! commit. All of them only ever run read-only Git plumbing. [`discovery`]
//! resolves repository and worktree identity before anything is loaded.

pub mod discovery;

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
};

use pitui_core::{Branch, CommitHash, GitPath, Tag, WorkingTreeChange};

use crate::{GitFailure, display_command, parser};

/// Largest Git stdout we keep for a single call; a larger response is an error
/// rather than an unbounded allocation.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// stderr is only ever reported as a failure reason, so longer output is cut.
const MAX_STDERR_BYTES: usize = 64 * 1024;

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

const HISTORY_FORMAT: &str = "--format=%H%x00%P%x00%an%x00%aI%x00%s%x00%D";

/// Fields per history record in [`HISTORY_FORMAT`], each one NUL-terminated.
const HISTORY_FIELDS: usize = 6;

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
    /// Newest first, at most `limit` rows.
    pub history: Vec<HistoryRow>,
    /// Object ids of the starting points [`history`] walked, as [`tips`] lists
    /// them; later pages of the same chain pass the same list so their order
    /// cannot shift, even when a ref moves in the meantime.
    pub tips: Vec<String>,
    pub changes: Vec<WorkingTreeChange>,
    /// History was truncated to the requested `limit`.
    pub has_more: bool,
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
    /// The stash tip, when at least one entry exists.
    pub stash: Option<CommitHash>,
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
    pub author: String,
    /// Author date in strict ISO 8601.
    pub date: String,
    pub subject: String,
    /// Ref names pointing at the commit, empty when undecorated.
    pub decorations: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Details {
    /// Whole commit message, subject plus body.
    pub message: String,
    /// Paths changed against the first parent, or against an empty tree for a
    /// root commit.
    pub paths: Vec<GitPath>,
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
    let root = worktree_root(cwd)?;
    let refs = refs(&root)?;
    let changes = status(&root)?;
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
    validate_tips(tips)?;
    let root = worktree_root(cwd)?;
    let refs = refs(&root)?;
    let changes = status(&root)?;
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
        history: page.rows,
        tips: tips.to_vec(),
        changes,
        has_more: page.has_more,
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

    Ok(Refs {
        branch,
        head,
        branches: parser::parse_branches(&branches.stdout),
        tags: parse_tags(&tags.stdout),
        stash,
    })
}

/// Lists the working-tree changes of the worktree at `root`, untracked files
/// included.
pub fn status(root: &Path) -> Result<Vec<WorkingTreeChange>, GitFailure> {
    // `--no-optional-locks` keeps Git from refreshing the index while reading
    // it, so a refresh never writes to the repository it watches.
    let output = run(
        root,
        [
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
        ],
    )?;
    Ok(parser::parse_worktree_changes(&output.stdout))
}

/// The starting points of the history chain of `refs`: the commit every branch
/// and every tag points at, the stash tip and `HEAD`, each as a full object id
/// and listed once. Ids rather than ref names, because a ref moves with the
/// next commit while later pages of a chain must continue where its first page
/// ended.
pub fn tips(refs: &Refs) -> Vec<String> {
    let mut seen = HashSet::new();
    refs.branches
        .iter()
        .map(|branch| &branch.head.0)
        .chain(refs.tags.iter().map(|tag| &tag.target.0))
        .chain(refs.stash.iter().map(|stash| &stash.0))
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

/// Loads the message and changed paths of a single commit inside `root`.
pub fn details(root: &Path, oid: &CommitHash) -> Result<Details, GitFailure> {
    let oid = full_oid("git show --no-patch --format=format:%B <commit>", &oid.0)?;
    // The `^{commit}` suffix keeps a blob or tree object id from being read as
    // file contents instead of a commit.
    let commit = OsString::from(format!("{}^{{commit}}", oid.0));
    let message_output = run(
        root,
        [
            OsString::from("show"),
            OsString::from("--no-patch"),
            // Unlike the bare `--format=%B`, the `format:` spelling makes Git
            // append no record terminator, so stdout is exactly `%B`.
            OsString::from("--format=format:%B"),
            // Notes would otherwise be appended to the message we report.
            OsString::from("--no-notes"),
            OsString::from("--no-show-signature"),
            OsString::from("--no-color"),
            commit.clone(),
        ],
    )?;
    let path_output = run(
        root,
        [
            OsString::from("diff-tree"),
            OsString::from("--root"),
            OsString::from("--diff-merges=first-parent"),
            OsString::from("--no-commit-id"),
            OsString::from("--name-only"),
            OsString::from("-r"),
            OsString::from("--no-ext-diff"),
            OsString::from("--no-textconv"),
            OsString::from("--no-color"),
            OsString::from("-z"),
            commit,
        ],
    )?;

    Ok(Details {
        // Git adds no record terminator here, so this only drops the newline
        // that ends the commit object's message; whitespace the author left at
        // the end of the message is part of it.
        message: line(&message_output.stdout),
        paths: changed_paths(&path_output.stdout),
    })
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

/// Splits `-z` log output into fixed six-field records. NUL never occurs inside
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
        date: lossy(fields[3]),
        subject: lossy(fields[4]),
        decorations: lossy(fields[5]),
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

fn changed_paths(bytes: &[u8]) -> Vec<GitPath> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| GitPath::from_bytes(path.to_vec()))
        .collect()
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
    let args = args
        .into_iter()
        .map(|argument| argument.as_ref().to_os_string())
        .collect::<Vec<_>>();
    let mut command = Command::new("git");
    command
        // `core.fsmonitor` can name a command Git would run inside the
        // repository; a read-only snapshot never needs it.
        .args(["-c", "core.fsmonitor=false"])
        .args(&args)
        .current_dir(cwd)
        .env("GIT_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(if input.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in REPOSITORY_ENV {
        command.env_remove(name);
    }
    hide_console(&mut command);

    let shown = display_command(&args);
    let mut child = command
        .spawn()
        .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let stdin = child.stdin.take();
    // All pipes are served concurrently so Git never blocks on a full pipe
    // while this thread waits on another one: a long tip list is written at
    // the same time as stdout is drained. The child is always reaped.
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
    if exceeded {
        return Err(GitFailure::new(
            shown,
            format!("Git response exceeded {MAX_OUTPUT_BYTES} bytes"),
        ));
    }
    if status
        .code()
        .is_some_and(|code| expected_exit_codes.contains(&code))
    {
        Ok(Output {
            status,
            stdout,
            stderr,
        })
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
