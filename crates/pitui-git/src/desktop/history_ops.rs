//! The history of one path: every commit that touched a file — following it
//! through its renames — or anything under a directory, and the commits that
//! changed a range of lines of one file: the lists behind the client's file
//! history view and its "follow these lines further back" step.
//!
//! What Git does here was verified with 2.54 and 2.56, and the code relies on it:
//!
//! * One `git log --follow --raw --numstat -z --format=<record> --max-count=<n>
//!   <commit> -- :(literal)<path>` answers a file request, and the same walk
//!   with `-M` instead of `--follow` answers a directory request. Git lists
//!   every commit that changed anything the pathspec names and nothing else; a
//!   `:(literal)` pathspec keeps a sibling that shares the prefix (`docs-old`
//!   next to `docs`) out of a `docs` request. `--follow` takes exactly one path
//!   and follows it through its renames, so a rename is one entry naming both
//!   files; it also hides a merge that resolved a conflict in the file, which
//!   the walk without it lists — either way this module reports what Git lists.
//! * Each record is `\x01<H>\0<aI>\0<aN>\0<aE>\0<s>\0` — the last NUL is the
//!   terminator `-z` asks for — then `\n`, then one `--raw` entry per changed
//!   path, then one `--numstat` entry per changed path, in the same order. A
//!   raw entry is `:<old mode> <new mode> <old id> <new id> <status>\0<path>\0`,
//!   the old and then the new path after a rename or a copy; a numstat entry is
//!   `<added>\t<removed>\t<path>\0`, `<added>\t<removed>\t\0<old>\0<new>\0` for a
//!   rename, and `-\t-\t<path>\0` for binary content. Paths come as the bytes
//!   in the tree: `-z` keeps Git from quoting them. A merge commit has no
//!   entries at all — `git log` prints no diff for a merge without `-m` or
//!   `-c`, not even the newline before it — and then reads as a modification
//!   without line counts.
//! * `git log -L<start>,<end>:<path> <commit>` walks the lines of one range
//!   back through the commits that changed them, through renames, and prints
//!   per commit `\x01<H>\0<aI>\0<aN>\0<aE>\0<s>\n\n` and a patch holding only
//!   the hunks the tracked lines map to. The path is a plain file name there,
//!   never a pathspec, and it must exist in the tree of the revision named —
//!   otherwise Git says "There is no path <p> in the commit". Git clips a range
//!   that runs past the end of the file, refuses one that starts past it, and
//!   runs a reversed one as if it were not; all three are refused here against
//!   the file's own line count before Git runs. The patch headers name the file
//!   as `--- a/<old>` and `+++ b/<new>`, C-quoted (`"b/dir/\344\270\255.md"`)
//!   and followed by a tab when the name is not plain ASCII; a binary change
//!   prints no headers at all, so its entry names the requested path and has
//!   no hunks.

use std::{ffi::OsString, fmt, path::Path, sync::atomic::AtomicBool};

use pitui_core::{CommitHash, GitPath};

use crate::GitFailure;

use super::{
    ChangeKind, DiffEnd,
    blob::{self, BlobRead},
    full_oid, is_full_oid, line, lossy,
    patch::{pathspec, refuse_outside_worktree},
    run_git_unless,
};

/// The most commits one history lists; a request for more is cut to it.
pub const MAX_HISTORY_ENTRIES: usize = 5000;

/// The most changed paths one directory entry names; `paths_total` counts them
/// all.
pub const MAX_HISTORY_PATHS: usize = 50;

/// The record of every walk: `\x01` before the id so no subject can be read as
/// the start of a commit, and NUL between the fields so no subject, name or
/// mail can be read as the end of one.
const RECORD: &str = "--format=%x01%H%x00%aI%x00%aN%x00%aE%x00%s";

const RECORD_START: &[u8] = b"\x01";

const FILE_COMMAND: &str =
    "git log --follow --raw --numstat -z --format=<record> <commit> -- :(literal)<path>";

const DIRECTORY_COMMAND: &str =
    "git log -M --raw --numstat -z --format=<record> <commit> -- :(literal)<path>";

const LINE_COMMAND: &str = "git log --format=<record> -L<start>,<end>:<path> <commit>";

const HEAD_COMMAND: &str = "git rev-parse --verify --quiet HEAD";

/// What history to list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryRequest {
    /// The file — or the directory when `directory` is set — relative to the
    /// root of the worktree.
    pub path: GitPath,
    /// List every commit that changed anything under `path`, which then has to
    /// be a directory; renames are detected across it.
    pub directory: bool,
    /// The commit to walk from; `HEAD` when `None`. A full id, never a name:
    /// the client resolves names itself, and nothing else is handed to Git.
    pub from: Option<CommitHash>,
    /// The most entries to list; cut to [`MAX_HISTORY_ENTRIES`].
    pub limit: usize,
}

/// One page of the history of a path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileHistory {
    /// Newest first.
    pub entries: Vec<FileHistoryEntry>,
    /// Git had more commits than the limit; the client asks again from the
    /// last entry to see them.
    pub has_more: bool,
    /// The path the request named, as the client sees it.
    pub path: String,
}

/// One commit that changed the requested path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileHistoryEntry {
    pub oid: CommitHash,
    /// The first eight characters of `oid`.
    pub short: String,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    /// The author date in strict ISO 8601, as Git's `%aI` prints it.
    pub date: String,
    /// What happened to the file. For a directory: what every changed path
    /// shares, `Modified` when they differ — and for a merge Git listed
    /// without a diff.
    pub kind: ChangeKind,
    /// The path after the change — for a directory, the requested path.
    pub path: String,
    /// The path before a rename or a copy; `None` for a directory.
    pub previous_path: Option<String>,
    /// Lines added over the listed paths; `None` when any of them is binary.
    pub added: Option<u32>,
    /// Lines removed over the listed paths; `None` when any of them is binary.
    pub removed: Option<u32>,
    /// Any listed path is binary.
    pub binary: bool,
    /// The paths Git listed for this commit, at most [`MAX_HISTORY_PATHS`] of
    /// them: one for a file, none for a merge.
    pub paths: Vec<String>,
    /// How many paths Git listed for this commit, all of them counted.
    pub paths_total: usize,
}

/// Why a history did not run, or did not answer what was asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HistoryError {
    /// The cancel flag was set: Git was stopped and nothing it printed counts.
    Cancelled,
    /// Git ran and refused, in its own words.
    Git(GitFailure),
    /// The request was refused before Git ran; the sentence says why.
    Refused(String),
}

impl fmt::Display for HistoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(formatter, "stopped"),
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Refused(reason) => write!(formatter, "{reason}"),
        }
    }
}

impl std::error::Error for HistoryError {}

impl From<GitFailure> for HistoryError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// What line history to list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineHistoryRequest {
    /// The file whose lines are followed, relative to the root of the
    /// worktree.
    pub path: GitPath,
    /// The commit to start from; `HEAD` when `None`. A full id, never a name.
    pub from: Option<CommitHash>,
    /// The first line followed, counting from 1.
    pub start: u32,
    /// The last line followed, inclusive.
    pub end: u32,
    /// The most entries to list; cut to [`MAX_HISTORY_ENTRIES`].
    pub limit: usize,
}

/// One page of the history of a range of lines.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineHistory {
    /// Newest first.
    pub entries: Vec<LineHistoryEntry>,
    /// Git had more commits than the limit.
    pub has_more: bool,
}

/// One commit that changed the requested lines.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineHistoryEntry {
    pub oid: CommitHash,
    /// The first eight characters of `oid`.
    pub short: String,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    /// The author date in strict ISO 8601, as Git's `%aI` prints it.
    pub date: String,
    /// The file the hunks are against: the new name after a rename, the old
    /// name for a deletion, the requested path for a binary change.
    pub path: String,
    /// The hunks of the commit that touch the tracked lines, in the order Git
    /// printed them; empty for a binary change.
    pub hunks: Vec<HunkRange>,
}

/// Where in both versions of a file one hunk sits, as Git's `@@` header says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HunkRange {
    /// The first line of the hunk in the old file; 0 for an addition.
    pub old_start: u32,
    pub old_lines: u32,
    /// The first line of the hunk in the new file; 0 for a deletion.
    pub new_start: u32,
    pub new_lines: u32,
}

/// Why a line history did not run, or did not answer what was asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LineHistoryError {
    /// The cancel flag was set: Git was stopped and nothing it printed counts.
    Cancelled,
    /// Git ran and refused, in its own words.
    Git(GitFailure),
    /// The request was refused before Git ran; the sentence says why.
    Refused(String),
    /// The range does not lie inside the file at the commit named: `lines` is
    /// how many the file has there.
    Range { start: u32, end: u32, lines: u32 },
    /// The commit named has no file at the path.
    Missing { path: String },
    /// The file at the commit is larger than this module reads; nothing of it
    /// was read.
    TooLarge { size: u64 },
}

impl fmt::Display for LineHistoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(formatter, "stopped"),
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Refused(reason) => write!(formatter, "{reason}"),
            Self::Range { start, end, lines } => write!(
                formatter,
                "lines {start}..={end} lie outside a file of {lines} lines"
            ),
            Self::Missing { path } => write!(formatter, "no file at {path}"),
            Self::TooLarge { size } => write!(
                formatter,
                "the file holds {size} bytes, more than this client reads for line history"
            ),
        }
    }
}

impl std::error::Error for LineHistoryError {}

impl From<GitFailure> for LineHistoryError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Lists the commits that changed `request.path`, newest first, following the
/// file through its renames — or, for a directory request, everything under
/// the path, renames detected across it.
///
/// The walk asks Git for one entry more than the limit, so `has_more` is what
/// Git had and not a guess. Nothing is read from the working tree: an unborn
/// `HEAD` is an empty history rather than the failure `git log` would report.
/// Every failure names the command that could not be answered, as it would be
/// typed.
pub fn file_history(
    root: &Path,
    request: &HistoryRequest,
    cancel: &AtomicBool,
) -> Result<FileHistory, HistoryError> {
    refuse_path(&request.path).map_err(HistoryError::Refused)?;
    if let Some(oid) = &request.from {
        refuse_short_id(&oid.0).map_err(HistoryError::Refused)?;
    }
    let from = match start(root, request.from.as_ref(), cancel)? {
        Start::Cancelled => return Err(HistoryError::Cancelled),
        Start::Unborn => {
            return Ok(FileHistory {
                entries: Vec::new(),
                has_more: false,
                path: request.path.as_str().to_string(),
            });
        }
        Start::At(oid) => oid,
    };
    let limit = request.limit.clamp(1, MAX_HISTORY_ENTRIES);
    let mut args: Vec<OsString> = vec![
        OsString::from("log"),
        OsString::from(format!("--max-count={}", limit + 1)),
        // `--follow` is accepted for a directory too, so it is given only
        // where it is meant: a file request.
        OsString::from(if request.directory { "-M" } else { "--follow" }),
    ];
    args.extend(
        [
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-notes",
            "--no-show-signature",
            "--raw",
            "--numstat",
            "-z",
            RECORD,
        ]
        .map(OsString::from),
    );
    args.push(OsString::from(from.0));
    args.push(OsString::from("--"));
    args.push(pathspec(&request.path));
    let output = match run_git_unless(root, args, &[0], cancel)? {
        Some(output) => output,
        None => return Err(HistoryError::Cancelled),
    };
    let records = parse_log(
        if request.directory {
            DIRECTORY_COMMAND
        } else {
            FILE_COMMAND
        },
        &output.stdout,
    )?;
    let has_more = records.len() > limit;
    Ok(FileHistory {
        entries: records
            .into_iter()
            .take(limit)
            .map(|record| entry(record, request))
            .collect(),
        has_more,
        path: request.path.as_str().to_string(),
    })
}

/// Lists the commits that changed lines `start..=end` of `request.path`,
/// newest first, following the lines back through the commits that touched
/// them — the "blame these lines further back" step behind a blame view.
///
/// The range is checked against the file at the commit named before Git runs,
/// because Git clips a range past the end, refuses one that starts past it in
/// its own words, and runs a reversed one as if it were not. The walk asks for
/// one entry more than the limit, so `has_more` is what Git had.
pub fn line_history(
    root: &Path,
    request: &LineHistoryRequest,
    cancel: &AtomicBool,
) -> Result<LineHistory, LineHistoryError> {
    refuse_path(&request.path).map_err(LineHistoryError::Refused)?;
    if let Some(oid) = &request.from {
        refuse_short_id(&oid.0).map_err(LineHistoryError::Refused)?;
    }
    if request.start == 0 || request.start > request.end {
        return Err(LineHistoryError::Refused(format!(
            "lines {}..={} are not a range: the first line is 1 and the last is not before it",
            request.start, request.end
        )));
    }
    let from = match start(root, request.from.as_ref(), cancel)? {
        Start::Cancelled => return Err(LineHistoryError::Cancelled),
        Start::Unborn => {
            return Err(LineHistoryError::Refused(
                "HEAD names no commit yet, so there are no lines to follow".to_string(),
            ));
        }
        Start::At(oid) => oid,
    };
    // `-L` reads the file as a blob of the commit named, so the same read
    // tells whether there is a file to follow and how many lines it has.
    let read = blob::read(
        root,
        &DiffEnd::Commit(from.clone()),
        &request.path,
        blob::MAX_BLOB_BYTES,
    )?;
    let lines = match read {
        BlobRead::Missing => {
            return Err(LineHistoryError::Missing {
                path: request.path.as_str().to_string(),
            });
        }
        BlobRead::TooLarge { size } => return Err(LineHistoryError::TooLarge { size }),
        BlobRead::Present { bytes, .. } => count_lines(&bytes),
    };
    if request.end > lines {
        return Err(LineHistoryError::Range {
            start: request.start,
            end: request.end,
            lines,
        });
    }
    let limit = request.limit.clamp(1, MAX_HISTORY_ENTRIES);
    let mut args: Vec<OsString> = vec![
        OsString::from("log"),
        OsString::from(format!("--max-count={}", limit + 1)),
        OsString::from("--no-color"),
        OsString::from("--no-notes"),
        OsString::from("--no-show-signature"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--src-prefix=a/"),
        OsString::from("--dst-prefix=b/"),
        OsString::from(RECORD),
        line_argument(request),
    ];
    args.push(OsString::from(from.0));
    let output = match run_git_unless(root, args, &[0], cancel)? {
        Some(output) => output,
        None => return Err(LineHistoryError::Cancelled),
    };
    let records = parse_line_log(LINE_COMMAND, &output.stdout)?;
    let has_more = records.len() > limit;
    Ok(LineHistory {
        entries: records
            .into_iter()
            .take(limit)
            .map(|record| {
                let path = if record.path.is_empty() {
                    request.path.as_str().to_string()
                } else {
                    record.path
                };
                LineHistoryEntry {
                    short: record.oid.short().to_string(),
                    oid: record.oid,
                    subject: record.subject,
                    author: record.author,
                    author_email: record.author_email,
                    date: record.date,
                    path,
                    hunks: record.hunks,
                }
            })
            .collect(),
        has_more,
    })
}

/// The commit a walk starts from: the request's own, or `HEAD`.
enum Start {
    /// The cancel flag was set before `HEAD` could be read.
    Cancelled,
    /// `HEAD` names no commit yet; there is nothing to list.
    Unborn,
    At(CommitHash),
}

fn start(root: &Path, from: Option<&CommitHash>, cancel: &AtomicBool) -> Result<Start, GitFailure> {
    if let Some(oid) = from {
        return Ok(Start::At(oid.clone()));
    }
    match run_git_unless(
        root,
        ["rev-parse", "--verify", "--quiet", "HEAD"],
        &[0, 1],
        cancel,
    )? {
        None => Ok(Start::Cancelled),
        Some(output) if output.status.code() == Some(1) => Ok(Start::Unborn),
        Some(output) => Ok(Start::At(full_oid(HEAD_COMMAND, &line(&output.stdout))?)),
    }
}

/// The path of a request: never empty, never holding a NUL, and never naming
/// anything outside the worktree — refused here, because Git would read a
/// pathspec outside it as "no such path" and answer with nothing. The string
/// is the sentence that says why.
fn refuse_path(path: &GitPath) -> Result<(), String> {
    if path.as_bytes().is_empty() {
        return Err("the path is empty".to_string());
    }
    if path.as_bytes().contains(&0) {
        return Err(format!("{:?} holds a NUL byte", path.as_str()));
    }
    refuse_outside_worktree(&format!("git log -- {path}"), path).map_err(|failure| failure.stderr)
}

/// Accepts only complete object ids: a short one could be read by Git as
/// something else entirely once the repository grows. The string is the
/// sentence that says why.
fn refuse_short_id(oid: &str) -> Result<(), String> {
    if is_full_oid(oid) {
        return Ok(());
    }
    Err(format!(
        "{oid:?} is not a full commit id: the client resolves names itself, and nothing else is handed to Git"
    ))
}

/// `-L<start>,<end>:<path>` as one argument, with the path's own bytes: the
/// path is not a pathspec here and needs no quoting.
fn line_argument(request: &LineHistoryRequest) -> OsString {
    let mut argument = OsString::from(format!("-L{},{}:", request.start, request.end));
    argument.push(request.path.to_os_string());
    argument
}

/// One commit as [`parse_log`] reads it, before the request shapes it.
#[derive(Clone, Debug)]
struct Record {
    oid: CommitHash,
    date: String,
    author: String,
    author_email: String,
    subject: String,
    changes: Vec<Change>,
}

/// One changed path of a commit: what `--raw` says about it and what
/// `--numstat` counts.
#[derive(Clone, Debug)]
struct Change {
    kind: ChangeKind,
    path: String,
    previous_path: Option<String>,
    added: Option<u32>,
    removed: Option<u32>,
}

/// One commit as [`parse_line_log`] reads it.
#[derive(Clone, Debug)]
struct LineRecord {
    oid: CommitHash,
    date: String,
    author: String,
    author_email: String,
    subject: String,
    path: String,
    hunks: Vec<HunkRange>,
}

/// Reads every record of a `git log --raw --numstat -z` walk.
fn parse_log(command: &str, bytes: &[u8]) -> Result<Vec<Record>, GitFailure> {
    let mut records = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let Some(body) = rest.strip_prefix(RECORD_START) else {
            return Err(unexpected(
                command,
                "a record that does not start with its marker",
            ));
        };
        let (oid, body) = field(command, body)?;
        let (date, body) = field(command, body)?;
        let (author, body) = field(command, body)?;
        let (author_email, body) = field(command, body)?;
        let (subject, body) = field(command, body)?;
        let oid = full_oid(command, &lossy(oid))?;
        // The newline between the message and the diff is the one thing a
        // merge commit leaves out along with the diff.
        let mut body = body.strip_prefix(b"\n").unwrap_or(body);
        let mut raws = Vec::new();
        while body.first() == Some(&b':') {
            let (paths, after) = raw_entry(command, body)?;
            raws.push(paths);
            body = after;
        }
        let mut stats = Vec::new();
        while !body.is_empty() && body.first() != Some(&0x01) {
            let (counts, after) = numstat_entry(command, body)?;
            stats.push(counts);
            body = after;
        }
        if raws.len() != stats.len() {
            return Err(unexpected(
                command,
                "a commit whose --raw and --numstat entries do not match",
            ));
        }
        let mut changes = Vec::with_capacity(raws.len());
        for (paths, counts) in raws.into_iter().zip(stats) {
            if counts.path != paths.path || counts.previous_path != paths.previous_path {
                return Err(unexpected(
                    command,
                    "a commit whose --raw and --numstat entries name different paths",
                ));
            }
            changes.push(Change {
                kind: paths.kind,
                path: paths.path,
                previous_path: paths.previous_path,
                added: counts.added,
                removed: counts.removed,
            });
        }
        rest = body;
        records.push(Record {
            oid,
            date: lossy(date),
            author: lossy(author),
            author_email: lossy(author_email),
            subject: lossy(subject),
            changes,
        });
    }
    Ok(records)
}

/// The bytes up to the next NUL, and the rest behind that NUL.
fn field<'a>(command: &str, rest: &'a [u8]) -> Result<(&'a [u8], &'a [u8]), GitFailure> {
    let end = rest
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| unexpected(command, "a record that ended inside a field"))?;
    Ok((&rest[..end], &rest[end + 1..]))
}

/// What one `--raw` entry says about a changed path.
struct Paths {
    kind: ChangeKind,
    path: String,
    previous_path: Option<String>,
}

/// `:<old mode> <new mode> <old id> <new id> <status>`, then the path — the
/// old and then the new path after a rename or a copy — each NUL-terminated.
fn raw_entry<'a>(command: &str, rest: &'a [u8]) -> Result<(Paths, &'a [u8]), GitFailure> {
    let (token, rest) = field(command, rest)?;
    let status = match token.iter().rposition(|byte| *byte == b' ') {
        Some(space) => &token[space + 1..],
        None => token,
    };
    let Some(letter) = status.first().copied() else {
        return Err(unexpected(command, "a --raw entry without a status"));
    };
    let kind = ChangeKind::parse(letter);
    let (first, rest) = field(command, rest)?;
    if matches!(kind, ChangeKind::Renamed | ChangeKind::Copied) {
        let (second, rest) = field(command, rest)?;
        return Ok((
            Paths {
                kind,
                path: lossy(second),
                previous_path: Some(lossy(first)),
            },
            rest,
        ));
    }
    Ok((
        Paths {
            kind,
            path: lossy(first),
            previous_path: None,
        },
        rest,
    ))
}

/// What one `--numstat` entry counts: `<added>\t<removed>\t<path>`, with `-`
/// for binary content and an empty path slot for a rename, which names its
/// old and new path after it.
fn numstat_entry<'a>(command: &str, rest: &'a [u8]) -> Result<(Counts, &'a [u8]), GitFailure> {
    let (token, rest) = field(command, rest)?;
    // The third field is the path, tabs inside it included.
    let parts: Vec<&[u8]> = token.splitn(3, |byte| *byte == b'\t').collect();
    let [added, removed, path] = parts.as_slice() else {
        return Err(unexpected(
            command,
            "a --numstat entry with other than three fields",
        ));
    };
    let (added, removed) = (count(command, added)?, count(command, removed)?);
    if !path.is_empty() {
        return Ok((
            Counts {
                added,
                removed,
                path: lossy(path),
                previous_path: None,
            },
            rest,
        ));
    }
    let (old, rest) = field(command, rest)?;
    let (new, rest) = field(command, rest)?;
    Ok((
        Counts {
            added,
            removed,
            path: lossy(new),
            previous_path: Some(lossy(old)),
        },
        rest,
    ))
}

/// Line counts of one changed path, as the entry names them.
struct Counts {
    added: Option<u32>,
    removed: Option<u32>,
    path: String,
    previous_path: Option<String>,
}

/// A numstat count: `None` for `-`, the number of lines otherwise.
fn count(command: &str, value: &[u8]) -> Result<Option<u32>, GitFailure> {
    if value == b"-" {
        return Ok(None);
    }
    lossy(value)
        .parse()
        .map(Some)
        .map_err(|_| unexpected(command, "something other than a line count in --numstat"))
}

/// Shapes one record for a file request or a directory request.
fn entry(record: Record, request: &HistoryRequest) -> FileHistoryEntry {
    let Record {
        oid,
        date,
        author,
        author_email,
        subject,
        changes,
    } = record;
    // A directory entry is about the directory; a file entry about the file
    // as the commit left it — and, after a rename, as it found it.
    let (path, previous_path) = if request.directory {
        (request.path.as_str().to_string(), None)
    } else {
        changes
            .first()
            .map_or((request.path.as_str().to_string(), None), |change| {
                (change.path.clone(), change.previous_path.clone())
            })
    };
    let mut added = Some(0);
    let mut removed = Some(0);
    for change in &changes {
        added = sum(added, change.added);
        removed = sum(removed, change.removed);
    }
    FileHistoryEntry {
        short: oid.short().to_string(),
        kind: shared_kind(&changes),
        binary: changes.iter().any(|change| change.added.is_none()),
        paths: changes
            .iter()
            .map(|change| change.path.clone())
            .take(MAX_HISTORY_PATHS)
            .collect(),
        paths_total: changes.len(),
        oid,
        subject,
        author,
        author_email,
        date,
        path,
        previous_path,
        added,
        removed,
    }
}

/// Line counts of two paths, `None` as soon as one of them is binary.
fn sum(left: Option<u32>, right: Option<u32>) -> Option<u32> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.saturating_add(right)),
        _ => None,
    }
}

/// The one kind every changed path of a commit shares, `Modified` when they
/// differ — and for a merge commit that Git listed without a diff.
fn shared_kind(changes: &[Change]) -> ChangeKind {
    let Some(first) = changes.first() else {
        return ChangeKind::Modified;
    };
    if changes.iter().all(|change| change.kind == first.kind) {
        first.kind
    } else {
        ChangeKind::Modified
    }
}

/// Reads every record of a `git log -L` walk: the record, then the patch
/// headers that name the file, then the hunks.
fn parse_line_log(command: &str, bytes: &[u8]) -> Result<Vec<LineRecord>, GitFailure> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    // Every line ends with a newline; dropping the last one keeps an empty
    // piece from appearing after it.
    let text = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let rows: Vec<&[u8]> = text.split(|byte| *byte == b'\n').collect();
    let mut records = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        let Some(body) = rows[index].strip_prefix(RECORD_START) else {
            return Err(unexpected(
                command,
                "a record that does not start with its marker",
            ));
        };
        let fields: Vec<&[u8]> = body.splitn(5, |byte| *byte == 0).collect();
        let [oid, date, author, author_email, subject] = fields.as_slice() else {
            return Err(unexpected(command, "a record with other than five fields"));
        };
        let record = LineRecord {
            oid: full_oid(command, &lossy(oid))?,
            date: lossy(date),
            author: lossy(author),
            author_email: lossy(author_email),
            subject: lossy(subject),
            path: String::new(),
            hunks: Vec::new(),
        };
        index += 1;
        // Git leaves one empty line between the message and the patch.
        if rows.get(index).is_some_and(|row| row.is_empty()) {
            index += 1;
        }
        let mut new_path = None;
        let mut old_path = None;
        let mut hunks = Vec::new();
        while let Some(row) = rows.get(index) {
            if row.starts_with(RECORD_START) {
                break;
            }
            if let Some(name) = row.strip_prefix(b"+++ ") {
                if name != b"/dev/null" {
                    new_path = Some(header_path(name, b"b/"));
                }
            } else if let Some(name) = row.strip_prefix(b"--- ") {
                if name != b"/dev/null" {
                    old_path = Some(header_path(name, b"a/"));
                }
            } else if let Some(header) = row.strip_prefix(b"@@ ") {
                hunks.push(hunk_range(command, header)?);
            }
            index += 1;
        }
        records.push(LineRecord {
            path: new_path.or(old_path).unwrap_or_default(),
            hunks,
            ..record
        });
    }
    Ok(records)
}

/// The path of a `--- a/<path>` or `+++ b/<path>` header, behind `prefix`:
/// Git C-quotes a name with quotes, backslashes or bytes outside ASCII and
/// follows a quoted name with a tab.
fn header_path(name: &[u8], prefix: &[u8]) -> String {
    let bytes = match name.strip_prefix(b"\"") {
        Some(quoted) => unquote(quoted),
        None => name.strip_suffix(b"\t").unwrap_or(name).to_vec(),
    };
    lossy(bytes.strip_prefix(prefix).unwrap_or(&bytes))
}

/// The bytes of a C-quoted name up to its closing quote: `\"`, `\\`, the
/// usual one-letter escapes and up to three octal digits per byte.
fn unquote(quoted: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut rest = quoted;
    while let Some((&first, after)) = rest.split_first() {
        rest = after;
        match first {
            b'"' => break,
            b'\\' => {
                let Some((&escape, after)) = rest.split_first() else {
                    break;
                };
                rest = after;
                match escape {
                    b'n' => bytes.push(b'\n'),
                    b't' => bytes.push(b'\t'),
                    b'r' => bytes.push(b'\r'),
                    b'a' => bytes.push(0x07),
                    b'b' => bytes.push(0x08),
                    b'f' => bytes.push(0x0c),
                    b'v' => bytes.push(0x0b),
                    b'0'..=b'7' => {
                        let mut value = u32::from(escape - b'0');
                        for _ in 0..2 {
                            match rest.split_first() {
                                Some((&digit, after)) if (b'0'..=b'7').contains(&digit) => {
                                    value = value * 8 + u32::from(digit - b'0');
                                    rest = after;
                                }
                                _ => break,
                            }
                        }
                        if let Ok(byte) = u8::try_from(value) {
                            bytes.push(byte);
                        }
                    }
                    other => bytes.push(other),
                }
            }
            other => bytes.push(other),
        }
    }
    bytes
}

/// The two sides of a `@@ -<start>,<lines> +<start>,<lines> @@` header.
fn hunk_range(command: &str, header: &[u8]) -> Result<HunkRange, GitFailure> {
    let mut sides = header.split(|byte| *byte == b' ');
    let old = sides.next().unwrap_or_default();
    let new = sides.next().unwrap_or_default();
    let (old_start, old_lines) = hunk_side(old)
        .ok_or_else(|| unexpected(command, "a hunk header other than `@@ -a,b +c,d @@`"))?;
    let (new_start, new_lines) = hunk_side(new)
        .ok_or_else(|| unexpected(command, "a hunk header other than `@@ -a,b +c,d @@`"))?;
    Ok(HunkRange {
        old_start,
        old_lines,
        new_start,
        new_lines,
    })
}

/// `-3,2` is two lines from line 3; `-3` is line 3 alone.
fn hunk_side(value: &[u8]) -> Option<(u32, u32)> {
    let value = match value.first()? {
        b'-' | b'+' => &value[1..],
        _ => return None,
    };
    let (start, lines) = match value.iter().position(|byte| *byte == b',') {
        Some(comma) => (&value[..comma], &value[comma + 1..]),
        None => (value, &b"1"[..]),
    };
    Some((lossy(start).parse().ok()?, lossy(lines).parse().ok()?))
}

/// How many lines Git follows in `bytes`: every newline ends one, and a last
/// line without one still counts.
fn count_lines(bytes: &[u8]) -> u32 {
    let newlines = bytes.iter().filter(|byte| **byte == b'\n').count() as u32;
    newlines + u32::from(!bytes.is_empty() && !bytes.ends_with(b"\n"))
}

fn unexpected(command: &str, what: &str) -> GitFailure {
    GitFailure::new(command, format!("Git returned {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OID: &str = "9b78618a653819eb31576f1d86f27204892dcffa";

    /// Recorded `git log --raw --numstat -z` output of a directory walk: a
    /// deletion, then a rename.
    const LOG: &[u8] = b"\x0174fa01a9f7c865aa0e7489f3732cc241fa0ea64d\x002026-12-26T22:02:02+08:00\x00Pitui Test\x00pitui@example.invalid\x00Move x out of docs\x00\n:100644 000000 7b257eb 0000000 D\x00docs/x.md\x000\t2\tdocs/x.md\x00\x019b78618a653819eb31576f1d86f27204892dcffa\x002026-12-26T22:02:01+08:00\x00Pitui Test\x00pitui@example.invalid\x00Rename within docs\x00\n:100644 100644 9cc7888 e9618b6 R064\x00docs/z.md\x00docs/w.md\x001\t0\t\x00docs/z.md\x00docs/w.md\x00";

    fn flat<T: std::fmt::Debug>(value: &T) -> String {
        format!("{value:?}").replace('\n', " | ")
    }

    fn request(path: &str, directory: bool) -> HistoryRequest {
        HistoryRequest {
            path: GitPath::from_bytes(path.as_bytes().to_vec()),
            directory,
            from: None,
            limit: 10,
        }
    }

    /// The head of a record as Git prints it with [`RECORD`]: id, date,
    /// author, mail and subject, each NUL-terminated.
    fn record(oid: &str, subject: &str) -> String {
        format!(
            "\x01{oid}\x002026-12-26T22:02:02+08:00\x00Pitui Test\x00pitui@example.invalid\x00{subject}\x00"
        )
    }

    #[test]
    fn a_log_is_read_into_its_records() {
        let records = parse_log(DIRECTORY_COMMAND, LOG).unwrap();
        assert_eq!(records.len(), 2, "{}", flat(&records));
        let [moving, renaming] = records.as_slice() else {
            panic!("{}", flat(&records));
        };
        assert_eq!(renaming.oid.0, OID, "{}", flat(&renaming));
        assert_eq!(
            renaming.date,
            "2026-12-26T22:02:01+08:00",
            "{}",
            flat(&renaming)
        );
        assert_eq!(renaming.author, "Pitui Test", "{}", flat(&renaming));
        assert_eq!(
            renaming.author_email,
            "pitui@example.invalid",
            "{}",
            flat(&renaming)
        );
        assert_eq!(
            renaming.subject,
            "Rename within docs",
            "{}",
            flat(&renaming)
        );
        let [rename] = renaming.changes.as_slice() else {
            panic!("{}", flat(&renaming));
        };
        assert!(rename.kind == ChangeKind::Renamed, "{}", flat(rename));
        assert_eq!(rename.path, "docs/w.md", "{}", flat(rename));
        assert_eq!(
            rename.previous_path.as_deref(),
            Some("docs/z.md"),
            "{}",
            flat(rename)
        );
        assert_eq!(
            (rename.added, rename.removed),
            (Some(1), Some(0)),
            "{}",
            flat(rename)
        );
        let [deletion] = moving.changes.as_slice() else {
            panic!("{}", flat(&moving));
        };
        assert!(deletion.kind == ChangeKind::Deleted, "{}", flat(deletion));
        assert_eq!(deletion.path, "docs/x.md", "{}", flat(deletion));
        assert_eq!(
            (deletion.added, deletion.removed),
            (Some(0), Some(2)),
            "{}",
            flat(deletion)
        );
        let shaped = entry(renaming.clone(), &request("docs", true));
        assert!(shaped.kind == ChangeKind::Renamed, "{}", flat(&shaped));
        assert_eq!(shaped.paths, ["docs/w.md"], "{}", flat(&shaped));
        assert_eq!(shaped.path, "docs", "{}", flat(&shaped));
        assert_eq!(shaped.previous_path, None, "{}", flat(&shaped));
        assert_eq!(shaped.short, OID[..8], "{}", flat(&shaped));
    }

    #[test]
    fn a_merge_is_read_without_entries() {
        let bytes = format!(
            "{}{}\n:000000 100644 0000000 abd82df A\x00merge.txt\x001\t0\tmerge.txt\x00",
            record(OID, "Merge m2 with a resolution"),
            record(OID, "Add merge.txt on m1")
        );
        let records = parse_log(DIRECTORY_COMMAND, bytes.as_bytes()).unwrap();
        assert_eq!(records.len(), 2, "{}", flat(&records));
        let [merge, added] = records.as_slice() else {
            panic!("{}", flat(&records));
        };
        assert!(merge.changes.is_empty(), "{}", flat(&merge));
        assert_eq!(
            merge.subject,
            "Merge m2 with a resolution",
            "{}",
            flat(&merge)
        );
        assert_eq!(added.changes.len(), 1, "{}", flat(&added));
        let shaped = entry(merge.clone(), &request("merge.txt", false));
        assert!(shaped.kind == ChangeKind::Modified, "{}", flat(&shaped));
        assert_eq!(
            (shaped.added, shaped.removed),
            (Some(0), Some(0)),
            "{}",
            flat(&shaped)
        );
        assert!(shaped.paths.is_empty(), "{}", flat(&shaped));
        assert_eq!(shaped.path, "merge.txt", "{}", flat(&shaped));
    }

    #[test]
    fn a_binary_path_is_read_without_counts() {
        let bytes = format!(
            "{}\n:000000 100644 0000000 abd82df A\x00pic.png\x00-\t-\tpic.png\x00",
            record(OID, "Add a picture")
        );
        let records = parse_log(FILE_COMMAND, bytes.as_bytes()).unwrap();
        let [record] = records.as_slice() else {
            panic!("{}", flat(&records));
        };
        let [change] = record.changes.as_slice() else {
            panic!("{}", flat(&record));
        };
        assert_eq!(
            (change.added, change.removed),
            (None, None),
            "{}",
            flat(change)
        );
        let shaped = entry(record.clone(), &request("pic.png", false));
        assert!(shaped.binary, "{}", flat(&shaped));
        assert_eq!(
            (shaped.added, shaped.removed),
            (None, None),
            "{}",
            flat(&shaped)
        );
        assert!(shaped.kind == ChangeKind::Added, "{}", flat(&shaped));
        assert_eq!(shaped.paths, ["pic.png"], "{}", flat(&shaped));
        assert_eq!(shaped.paths_total, 1, "{}", flat(&shaped));
    }

    #[test]
    fn a_directory_entry_sums_its_paths_and_caps_them() {
        let mut changes = Vec::new();
        for number in 0..60 {
            changes.push(Change {
                kind: ChangeKind::Added,
                path: format!("docs/{number}.md"),
                previous_path: None,
                added: Some(2),
                removed: Some(0),
            });
        }
        changes.push(Change {
            kind: ChangeKind::Deleted,
            path: "docs/gone.md".to_string(),
            previous_path: None,
            added: None,
            removed: None,
        });
        let shaped = entry(
            Record {
                oid: CommitHash("a".repeat(40)),
                date: String::new(),
                author: String::new(),
                author_email: String::new(),
                subject: String::new(),
                changes,
            },
            &request("docs", true),
        );
        assert_eq!(shaped.paths.len(), MAX_HISTORY_PATHS, "{}", flat(&shaped));
        assert_eq!(shaped.paths_total, 61, "{}", flat(&shaped));
        assert_eq!(shaped.path, "docs", "{}", flat(&shaped));
        assert_eq!(shaped.previous_path, None, "{}", flat(&shaped));
        assert!(shaped.kind == ChangeKind::Modified, "{}", flat(&shaped));
        assert!(shaped.binary, "{}", flat(&shaped));
        assert_eq!(
            (shaped.added, shaped.removed),
            (None, None),
            "{}",
            flat(&shaped)
        );
    }

    #[test]
    fn a_log_that_does_not_hold_together_is_an_error() {
        let odd = format!(
            "{}\n:000000 100644 0000000 abd82df A\x00a.txt\x00",
            record(OID, "Subject")
        );
        let error = parse_log(FILE_COMMAND, odd.as_bytes()).unwrap_err();
        assert!(error.stderr.contains("do not match"), "{}", flat(&error));
        let odd = format!(
            "{}\n:000000 100644 0000000 abd82df A\x00a.txt\x001\t0\tb.txt\x00",
            record(OID, "Subject")
        );
        let error = parse_log(FILE_COMMAND, odd.as_bytes()).unwrap_err();
        assert!(error.stderr.contains("different paths"), "{}", flat(&error));
        let error = parse_log(FILE_COMMAND, record("512", "Subject").as_bytes()).unwrap_err();
        assert!(
            error.stderr.contains("full 40 or 64 digit"),
            "{}",
            flat(&error)
        );
        let error = parse_log(FILE_COMMAND, b"Subject\x00").unwrap_err();
        assert!(error.stderr.contains("marker"), "{}", flat(&error));
        let error = parse_log(FILE_COMMAND, b"\x01").unwrap_err();
        assert!(error.stderr.contains("inside a field"), "{}", flat(&error));
    }

    #[test]
    fn header_paths_are_unquoted() {
        assert_eq!(header_path(b"b/plain.txt", b"b/"), "plain.txt");
        assert_eq!(header_path(b"b/b/plain.txt", b"b/"), "b/plain.txt");
        assert_eq!(
            header_path(
                b"\"b/dir/\\344\\270\\255\\346\\226\\207 space.md\"\t",
                b"b/"
            ),
            "dir/中文 space.md"
        );
        assert_eq!(
            header_path(b"\"b/dir/quote\\\"name.txt\"", b"b/"),
            "dir/quote\"name.txt"
        );
        assert_eq!(header_path(b"\"b/tab\\tname\"", b"b/"), "tab\tname");
    }

    #[test]
    fn hunk_headers_are_read() {
        let range = hunk_range(LINE_COMMAND, b"-0,0 +1,2 @@ func ctx with spaces").unwrap();
        assert_eq!(
            range,
            HunkRange {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: 2
            }
        );
        let range = hunk_range(LINE_COMMAND, b"-3 +3,1 @@").unwrap();
        assert_eq!(
            range,
            HunkRange {
                old_start: 3,
                old_lines: 1,
                new_start: 3,
                new_lines: 1
            }
        );
        assert!(hunk_range(LINE_COMMAND, b"nonsense").is_err());
        assert!(hunk_range(LINE_COMMAND, b"-a,b +1,1 @@").is_err());
    }

    #[test]
    fn a_line_log_is_read_with_its_hunks() {
        let bytes = format!(
            "\x01{OID}\x002026-12-26T22:06:23+08:00\x00Pitui Test\x00pitui@example.invalid\x00Only whitespace on line three\n\ndiff --git a/renamed.txt b/renamed.txt\nindex b524711.f5b5d6b 100755\n--- a/renamed.txt\n+++ b/renamed.txt\n@@ -3,2 +3,2 @@\n-THREE\n+THREE   \n four\n\x01{OID}\x002026-12-26T22:05:00+08:00\x00Pitui Test\x00pitui@example.invalid\x00Root\n\ndiff --git a/x.txt b/renamed.txt\nsimilarity index 90%\nrename from x.txt\nrename to renamed.txt\n--- a/x.txt\n+++ \"b/renamed.txt\"\t\n@@ -1,0 +2,1 @@\n+four\n"
        );
        let records = parse_line_log(LINE_COMMAND, bytes.as_bytes()).unwrap();
        assert_eq!(records.len(), 2, "{}", flat(&records));
        let [newer, older] = records.as_slice() else {
            panic!("{}", flat(&records));
        };
        assert_eq!(
            newer.subject,
            "Only whitespace on line three",
            "{}",
            flat(&newer)
        );
        assert_eq!(newer.path, "renamed.txt", "{}", flat(&newer));
        assert_eq!(newer.date, "2026-12-26T22:06:23+08:00", "{}", flat(&newer));
        assert_eq!(newer.author, "Pitui Test", "{}", flat(&newer));
        assert_eq!(
            newer.hunks,
            vec![HunkRange {
                old_start: 3,
                old_lines: 2,
                new_start: 3,
                new_lines: 2
            }],
            "{}",
            flat(&newer)
        );
        assert_eq!(older.path, "renamed.txt", "{}", flat(&older));
        assert_eq!(older.subject, "Root", "{}", flat(&older));
        assert_eq!(
            older.hunks,
            vec![HunkRange {
                old_start: 1,
                old_lines: 0,
                new_start: 2,
                new_lines: 1
            }],
            "{}",
            flat(&older)
        );
        assert!(parse_line_log(LINE_COMMAND, b"").unwrap().is_empty());
        let error = parse_line_log(LINE_COMMAND, b"no marker here\n").unwrap_err();
        assert!(error.stderr.contains("marker"), "{}", flat(&error));
        let error = parse_line_log(
            LINE_COMMAND,
            format!("{}\n\nonly a patch", record("oid", "Subject")).as_bytes(),
        )
        .unwrap_err();
        assert!(
            error.stderr.contains("full 40 or 64 digit"),
            "{}",
            flat(&error)
        );
        let error = parse_line_log(LINE_COMMAND, b"\x01").unwrap_err();
        assert!(error.stderr.contains("five fields"), "{}", flat(&error));
    }

    #[test]
    fn a_binary_change_is_read_without_hunks() {
        let bytes = format!(
            "{}\n\ndiff --git a/bin.dat b/bin.dat\nnew file mode 100644\nindex 0000000..4ea903e\nBinary files /dev/null and b/bin.dat differ\n",
            record(OID, "binary")
        );
        let records = parse_line_log(LINE_COMMAND, bytes.as_bytes()).unwrap();
        let [record] = records.as_slice() else {
            panic!("{}", flat(&records));
        };
        assert!(record.hunks.is_empty(), "{}", flat(&record));
        assert_eq!(record.path, "", "{}", flat(&record));
    }

    #[test]
    fn lines_are_counted_the_way_git_follows_them() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"a\nb"), 2);
        assert_eq!(count_lines(b"a\nb\n"), 2);
        assert_eq!(count_lines(b"\n\n\n"), 3);
        assert_eq!(count_lines(b"a\r\nb\r\n"), 2);
    }

    #[test]
    fn the_line_argument_carries_the_path_verbatim() {
        let request = LineHistoryRequest {
            path: GitPath::from_bytes("dir/a b[1].txt".as_bytes().to_vec()),
            from: None,
            start: 3,
            end: 7,
            limit: 10,
        };
        let argument = line_argument(&request);
        assert_eq!(argument.to_string_lossy(), "-L3,7:dir/a b[1].txt");
    }

    #[test]
    fn paths_and_ids_are_refused_before_git_runs() {
        assert!(refuse_path(&GitPath::from_bytes(Vec::new())).is_err());
        assert!(refuse_path(&GitPath::from_bytes(b"a\0b".to_vec())).is_err());
        assert!(refuse_path(&GitPath::from_bytes(b"../x".to_vec())).is_err());
        assert!(refuse_path(&GitPath::from_bytes(b"/etc/passwd".to_vec())).is_err());
        assert!(refuse_path(&GitPath::from_bytes(b"docs/x.md".to_vec())).is_ok());
        assert!(refuse_short_id("9b78618").is_err());
        assert!(refuse_short_id("HEAD").is_err());
        assert!(refuse_short_id(OID).is_ok());
    }
}
