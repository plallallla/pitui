//! `git blame`: who wrote each line of a file, where each line came from, and
//! the commit behind "blame the previous revision of these lines" — the data
//! behind the client's blame view and its line history step.
//!
//! What Git does here was verified with 2.54 and 2.56, and the code relies on it:
//!
//! * `git blame --porcelain [-w] [-M -C] [--ignore-rev <oid>]… [<commit>] -- <path>`
//!   blames the file as the commit holds it, or as the working tree holds it
//!   when no commit is named; uncommitted lines then carry the all-zero id and
//!   the author "Not Committed Yet". The path after `--` is a plain file name,
//!   never a pathspec — `:(literal)` magic would be taken literally — so its
//!   bytes are passed as they are, and a name starting with `-` is still a
//!   name. `--no-color` is not passed: blame reads it as an ambiguous prefix of
//!   `--no-color-lines` and `--no-color-by-age` and exits 129, while porcelain
//!   output never carries color whatever the configuration says. An untracked
//!   file is refused by Git ("no such path <p> in HEAD").
//! * Porcelain output goes by groups of consecutive lines of one commit:
//!   `<oid> <original line> <final line> <group size>` for the first line,
//!   then — only for the first group of that commit in the output — its
//!   details: `author`, `author-mail <<mail>>`, `author-time <unix>`,
//!   `author-tz ±HHMM`, the committer's four, `summary`, `previous <oid>
//!   <path>` when the lines came from the parent commit or, with movement
//!   detected, from another file, `boundary` for a root commit, and `filename`;
//!   then the line's content behind one TAB. Every further line repeats the
//!   short header (`<oid> <original> <final>`, without the size) and its
//!   content only, so a commit's details are read once and kept by id — a later
//!   group of the same commit inherits where its first group came from, which
//!   is all Git says about it. A file without a trailing newline still gets
//!   its last line, Git adding the newline; a CRLF file keeps its `\r` at the
//!   end of every line.
//! * Binary content is printed as raw bytes cut at newlines, so it is refused
//!   here first, by Git's own rule for a binary file: a NUL among its first
//!   8000 bytes. The line count of the file is read beforehand too, and a blame
//!   of another count is a failure rather than a view with lines missing.
//! * `-w` ignores every whitespace change, `--ignore-rev <oid>` attributes a
//!   revision's lines to the previous revision, and `-M -C` follows lines that
//!   moved between files changed in the same commit — a block of at least 40
//!   alphanumeric characters, the smallest block Git scores.
//! * `git rev-parse --verify --quiet <oid>^1` exits 1 for a root commit and
//!   prints the parent otherwise.
//!
//! Times are formatted by this module from the unix seconds and the offset Git
//! names, in strict ISO 8601 with the author's own offset: no date library is
//! pulled in for one format, and no local time zone of the machine leaks into
//! what a commit recorded.

use std::{collections::HashMap, ffi::OsString, fmt, path::Path, sync::atomic::AtomicBool};

use pitui_core::{CommitHash, GitPath};

use crate::GitFailure;

use super::{
    DiffEnd,
    blob::{self, BlobRead},
    full_oid, is_full_oid, lossy, optional,
    patch::refuse_outside_worktree,
    run_git_unless,
};

/// The most bytes of one file a blame reads; a larger file is reported, not
/// blamed — four mebibytes hold a million lines as it is.
pub const MAX_BLAME_BYTES: usize = 4 * 1024 * 1024;

/// How far into a file a NUL is looked for before the file counts as binary,
/// the length Git's own diff looks at.
const BINARY_PROBE_BYTES: usize = 8000;

const BLAME_COMMAND: &str =
    "git blame --porcelain [-w] [-M -C] [--ignore-rev <oid>]… [<commit>] -- <path>";

const PARENT_COMMAND: &str = "git rev-parse --verify --quiet <commit>^1";

/// What to blame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlameRequest {
    /// The file, relative to the root of the worktree.
    pub path: GitPath,
    /// The commit whose version is blamed; the working tree when `None`. A
    /// full id, never a name: the client resolves names itself, and nothing
    /// else is handed to Git.
    pub at: Option<CommitHash>,
    /// Ignore every whitespace change (`-w`): a line re-indented counts as
    /// the older commit's.
    pub ignore_whitespace: bool,
    /// Follow lines that moved between files changed in the same commit
    /// (`-M -C`).
    pub detect_movement: bool,
    /// Revisions whose changes are left out (`--ignore-rev`): their lines are
    /// attributed to the previous revision. Full ids.
    pub ignore: Vec<CommitHash>,
}

/// The blame of one file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Blame {
    /// The path the request named, as the client sees it.
    pub path: String,
    /// Every line of the file, in order.
    pub lines: Vec<BlameLine>,
    /// The commits the lines belong to, in the order Git first named them;
    /// `BlameLine::commit` indexes into this.
    pub commits: Vec<BlameCommit>,
}

/// One line of a blame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlameLine {
    /// The line's number in the file, counting from 1.
    pub number: u32,
    /// The line without its newline; a CRLF file keeps its `\r`.
    pub text: String,
    /// The commit the line belongs to, into [`Blame::commits`]; `None` for an
    /// uncommitted line, which Git gives the all-zero id.
    pub commit: Option<usize>,
    /// The commit is a root commit: the line was born there, as far as this
    /// blame follows.
    pub boundary: bool,
    /// The commit and path the lines of this group came from — the parent's
    /// version of the file, or another file when movement was detected. The
    /// step behind "blame these lines further back".
    pub previous: Option<(CommitHash, String)>,
}

/// One commit lines of the file belong to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlameCommit {
    pub oid: CommitHash,
    /// The first eight characters of `oid`.
    pub short: String,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    /// The author time in strict ISO 8601 with the author's own offset.
    pub time: String,
    /// A root commit.
    pub boundary: bool,
    /// How many lines of this file the commit owns.
    pub lines: u32,
}

/// Why a blame did not run, or did not answer what was asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BlameError {
    /// The cancel flag was set: Git was stopped and nothing it printed counts.
    Cancelled,
    /// Git ran and refused, in its own words.
    Git(GitFailure),
    /// The request was refused before Git ran; the sentence says why.
    Refused(String),
    /// There is no file at the path on the end named.
    Missing { path: String },
    /// The file is larger than [`MAX_BLAME_BYTES`]; nothing of it was read.
    TooLarge { size: u64 },
    /// The file is binary; a blame of it is nothing to show line by line.
    Binary { path: String },
}

impl fmt::Display for BlameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(formatter, "stopped"),
            Self::Git(failure) => write!(formatter, "{failure}"),
            Self::Refused(reason) => write!(formatter, "{reason}"),
            Self::Missing { path } => write!(formatter, "no file at {path}"),
            Self::TooLarge { size } => write!(
                formatter,
                "the file holds {size} bytes, more than this client blames"
            ),
            Self::Binary { path } => write!(formatter, "{path} is a binary file"),
        }
    }
}

impl std::error::Error for BlameError {}

impl From<GitFailure> for BlameError {
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// Blames every line of `request.path` — as the working tree holds it, or as
/// the commit named holds it — and names the commit behind each.
///
/// The file is read first: a missing, a too large and a binary file are
/// reported before Git runs, and the line count read there is what the blame
/// is checked against, so no line is ever silently missing from the view. Every
/// failure names the command that could not be answered, as it would be typed.
pub fn blame(
    root: &Path,
    request: &BlameRequest,
    cancel: &AtomicBool,
) -> Result<Blame, BlameError> {
    refuse_path(&request.path).map_err(BlameError::Refused)?;
    if let Some(at) = &request.at {
        refuse_short_id(&at.0).map_err(BlameError::Refused)?;
    }
    for oid in &request.ignore {
        refuse_short_id(&oid.0)
            .map_err(|reason| BlameError::Refused(format!("{reason} (`ignore`)")))?;
    }
    let end = request
        .at
        .clone()
        .map_or(DiffEnd::Worktree, DiffEnd::Commit);
    let read = blob::read(root, &end, &request.path, MAX_BLAME_BYTES)?;
    let bytes = match read {
        BlobRead::Missing => {
            return Err(BlameError::Missing {
                path: request.path.as_str().to_string(),
            });
        }
        BlobRead::TooLarge { size } => return Err(BlameError::TooLarge { size }),
        BlobRead::Present { bytes, .. } => bytes,
    };
    // Git's own rule for binary content, the one its diff follows; it would
    // otherwise print the bytes as they are, cut at newlines.
    if bytes.iter().take(BINARY_PROBE_BYTES).any(|byte| *byte == 0) {
        return Err(BlameError::Binary {
            path: request.path.as_str().to_string(),
        });
    }
    let expected = count_lines(&bytes);
    let mut args: Vec<OsString> = vec![OsString::from("blame"), OsString::from("--porcelain")];
    if request.ignore_whitespace {
        args.push(OsString::from("-w"));
    }
    if request.detect_movement {
        args.extend([OsString::from("-M"), OsString::from("-C")]);
    }
    for oid in &request.ignore {
        args.push(OsString::from("--ignore-rev"));
        args.push(OsString::from(oid.0.clone()));
    }
    if let Some(at) = &request.at {
        args.push(OsString::from(at.0.clone()));
    }
    // The path is a file name here, not a pathspec: its bytes go to Git as
    // they are, behind a `--` that keeps a leading `-` a part of the name.
    args.push(OsString::from("--"));
    args.push(request.path.to_os_string());
    let output = match run_git_unless(root, args, &[0], cancel)? {
        Some(output) => output,
        None => return Err(BlameError::Cancelled),
    };
    let (lines, mut commits) = parse_porcelain(BLAME_COMMAND, &output.stdout)?;
    if lines.len() as u32 != expected {
        let blamed = lines.len();
        return Err(GitFailure::new(
            BLAME_COMMAND,
            format!("Git blamed {blamed} lines of a file that holds {expected}"),
        )
        .into());
    }
    for line in &lines {
        if let Some(index) = line.commit {
            commits[index].lines += 1;
        }
    }
    Ok(Blame {
        path: request.path.as_str().to_string(),
        lines,
        commits,
    })
}

/// The first parent of the commit `oid`, or `None` for a root commit: the
/// commit a "blame these lines further back" step goes to.
///
/// Only a complete object id is accepted, so an oid can never be read as a
/// revision option, a range, or a path. Nothing else of the commit is read.
pub fn parent(root: &Path, oid: &CommitHash) -> Result<Option<CommitHash>, GitFailure> {
    if !is_full_oid(&oid.0) {
        return Err(GitFailure::new(
            PARENT_COMMAND,
            format!("Expected a full 40 or 64 digit commit id, got {:?}", oid.0),
        ));
    }
    let revision = format!("{}^1", oid.0);
    let Some(value) = optional(
        root,
        ["rev-parse", "--verify", "--quiet", revision.as_str()],
    )?
    else {
        return Ok(None);
    };
    Some(full_oid(PARENT_COMMAND, &value)).transpose()
}

/// The path of a request: never empty, never holding a NUL, and never naming
/// anything outside the worktree. The string is the sentence that says why.
fn refuse_path(path: &GitPath) -> Result<(), String> {
    if path.as_bytes().is_empty() {
        return Err("the path is empty".to_string());
    }
    if path.as_bytes().contains(&0) {
        return Err(format!("{:?} holds a NUL byte", path.as_str()));
    }
    refuse_outside_worktree(&format!("git blame -- {path}"), path).map_err(|failure| failure.stderr)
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

/// What the first group of a commit says about it.
#[derive(Default)]
struct Details {
    author: Option<String>,
    author_email: Option<String>,
    time: Option<i64>,
    offset: Option<i32>,
    summary: Option<String>,
    previous: Option<(CommitHash, String)>,
    boundary: bool,
}

impl Details {
    /// Reads one header line of a group's details; a line this client does not
    /// know is a failure rather than a commit shown half-described.
    fn absorb(&mut self, command: &str, row: &[u8]) -> Result<(), GitFailure> {
        if row == b"boundary" {
            self.boundary = true;
            return Ok(());
        }
        let Some((key, value)) = cut(row, b' ') else {
            return Err(unexpected(command, "a header line without a value"));
        };
        match key {
            b"author" => self.author = Some(lossy(value)),
            b"author-mail" => self.author_email = Some(lossy(mail(value))),
            b"author-time" => {
                self.time = Some(lossy(value).parse().map_err(|_| {
                    unexpected(command, "something other than a time in author-time")
                })?);
            }
            b"author-tz" => {
                self.offset = Some(
                    offset_minutes(&lossy(value))
                        .ok_or_else(|| unexpected(command, "a time zone other than ±HHMM"))?,
                );
            }
            b"summary" => self.summary = Some(lossy(value)),
            b"previous" => {
                let Some((oid, path)) = cut(value, b' ') else {
                    return Err(unexpected(command, "a previous header without a path"));
                };
                self.previous = Some((full_oid(command, &lossy(oid))?, lossy(path)));
            }
            // Read for completeness; nothing here shows them.
            b"filename" | b"committer" | b"committer-mail" | b"committer-time"
            | b"committer-tz" | b"padding" => {}
            other => {
                return Err(GitFailure::new(
                    command,
                    format!(
                        "Git returned a header line this client does not know: {}",
                        lossy(other)
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// The address between the angle brackets Git prints around it.
fn mail(value: &[u8]) -> &[u8] {
    value
        .strip_prefix(b"<")
        .and_then(|value| value.strip_suffix(b">"))
        .unwrap_or(value)
}

/// The bytes before the first `separator`, and the rest behind it.
fn cut(rest: &[u8], separator: u8) -> Option<(&[u8], &[u8])> {
    let at = rest.iter().position(|byte| *byte == separator)?;
    Some((&rest[..at], &rest[at + 1..]))
}

/// Where a commit already read sits in the blame, kept by id for the groups
/// that follow its first.
#[derive(Clone)]
struct Known {
    /// The commit's place in [`Blame::commits`]; `None` for the all-zero id
    /// of uncommitted lines, which belongs to no commit.
    index: Option<usize>,
    boundary: bool,
    previous: Option<(CommitHash, String)>,
}

/// Reads a `git blame --porcelain` answer: every line of the file with the
/// commit it belongs to, and the commits in the order Git first named them.
fn parse_porcelain(
    command: &str,
    bytes: &[u8],
) -> Result<(Vec<BlameLine>, Vec<BlameCommit>), GitFailure> {
    let mut lines = Vec::new();
    let mut commits = Vec::new();
    // Every row ends with a newline; dropping the last one keeps an empty
    // piece from appearing after it. Nothing at all is what Git says about an
    // empty file.
    let Some(text) = bytes.strip_suffix(b"\n") else {
        return Ok((lines, commits));
    };
    let rows: Vec<&[u8]> = text.split(|byte| *byte == b'\n').collect();
    let mut known: HashMap<&[u8], Known> = HashMap::new();
    let mut index = 0;
    while index < rows.len() {
        let (oid, number) = group_header(command, rows[index])?;
        index += 1;
        // The details come after the header, for the first group of a commit
        // only; the content line ends them.
        let mut details = Details::default();
        while index < rows.len() && !rows[index].starts_with(b"\t") {
            details.absorb(command, rows[index])?;
            index += 1;
        }
        let Some(content) = rows
            .get(index)
            .copied()
            .and_then(|row| row.strip_prefix(b"\t"))
        else {
            return Err(unexpected(
                command,
                "a group of lines without the line it describes",
            ));
        };
        index += 1;
        // Git numbers the lines of the file: a number out of order is a line
        // missing from what was read.
        if number != lines.len() as u32 + 1 {
            return Err(unexpected(command, "a line out of its order"));
        }
        let entry = match known.get(oid).cloned() {
            Some(entry) => entry,
            None => {
                let entry = remember(command, &lossy(oid), &details, &mut commits)?;
                known.insert(oid, entry.clone());
                entry
            }
        };
        lines.push(BlameLine {
            number,
            text: lossy(content),
            commit: entry.index,
            boundary: entry.boundary,
            previous: entry.previous,
        });
    }
    Ok((lines, commits))
}

/// `<oid> <original line> <final line>[ <group size>]`: the header of every
/// line, with the id and the line's number in the file.
fn group_header<'a>(command: &str, row: &'a [u8]) -> Result<(&'a [u8], u32), GitFailure> {
    let fields: Vec<&[u8]> = row.split(|byte| *byte == b' ').collect();
    let (oid, number) = match fields.as_slice() {
        [oid, _, number] | [oid, _, number, _] => (*oid, number),
        _ => {
            return Err(unexpected(
                command,
                "a group header other than `<oid> <from> <to>`",
            ));
        }
    };
    let oid_text = lossy(oid);
    if !is_full_oid(&oid_text) {
        return Err(GitFailure::new(
            command,
            format!("Expected a full 40 or 64 digit commit id, got {oid_text:?}"),
        ));
    }
    let number = lossy(number)
        .parse::<u32>()
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(|| unexpected(command, "a group header without a line number"))?;
    Ok((oid, number))
}

/// Keeps a commit the first time one of its groups appears, with everything
/// Git says about it there; uncommitted lines, by the all-zero id, belong to no
/// commit but still say where they came from.
fn remember(
    command: &str,
    oid: &str,
    details: &Details,
    commits: &mut Vec<BlameCommit>,
) -> Result<Known, GitFailure> {
    let previous = details.previous.clone();
    if oid.bytes().all(|byte| byte == b'0') {
        return Ok(Known {
            index: None,
            boundary: false,
            previous,
        });
    }
    let missing = |what: &str| unexpected(command, &format!("a commit without its {what}"));
    let oid = CommitHash(oid.to_string());
    commits.push(BlameCommit {
        short: oid.short().to_string(),
        subject: details.summary.clone().ok_or_else(|| missing("summary"))?,
        author: details.author.clone().ok_or_else(|| missing("author"))?,
        author_email: details
            .author_email
            .clone()
            .ok_or_else(|| missing("author-mail"))?,
        time: iso_time(
            details.time.ok_or_else(|| missing("author-time"))?,
            details.offset.ok_or_else(|| missing("author-tz"))?,
        ),
        boundary: details.boundary,
        lines: 0,
        oid,
    });
    Ok(Known {
        index: Some(commits.len() - 1),
        boundary: details.boundary,
        previous,
    })
}

/// A time as Git's `%aI` would print it: `unix` seconds at the fixed offset of
/// `offset_minutes`, in strict ISO 8601 with that offset (`+08:00`).
fn iso_time(unix: i64, offset_minutes: i32) -> String {
    let local = unix + i64::from(offset_minutes) * 60;
    let days = local.div_euclid(86_400);
    let seconds = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let (sign, hours, minutes) = if offset_minutes < 0 {
        ('-', -offset_minutes / 60, -offset_minutes % 60)
    } else {
        ('+', offset_minutes / 60, offset_minutes % 60)
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{sign}{hours:02}:{minutes:02}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}

/// The minutes of a `±HHMM` time zone as Git prints it, east of UTC positive.
fn offset_minutes(zone: &str) -> Option<i32> {
    let (sign, digits) = match zone.as_bytes().split_first()? {
        (b'+', digits) => (1, digits),
        (b'-', digits) => (-1, digits),
        _ => return None,
    };
    if digits.len() != 4 || !digits.iter().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let pair = |digits: &[u8]| i32::from((digits[0] - b'0') * 10 + digits[1] - b'0');
    Some(sign * (pair(&digits[..2]) * 60 + pair(&digits[2..])))
}

/// The civil date of a count of days since 1970-01-01, negative counts
/// included (Howard Hinnant's `civil_from_days`): the proleptic Gregorian
/// calendar, which is what Git's own ISO dates name.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_pointer = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_pointer + 2) / 5 + 1) as u32;
    let month = if month_pointer < 10 {
        month_pointer + 3
    } else {
        month_pointer - 9
    } as u32;
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// How many lines Git blames in `bytes`: every newline ends one, and a last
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

    const ROOT: &str = "d6c7abbcea614f6b249b84be03da06f66dfbbeef";
    const LATER: &str = "51fbd00468bbc5ad3ce9bd7fe9efcd6558705b9c";
    const ZERO: &str = "0000000000000000000000000000000000000000";

    fn flat<T: std::fmt::Debug>(value: &T) -> String {
        format!("{value:?}").replace('\n', " | ")
    }

    /// The porcelain answer for a five-line file: two lines of the root
    /// commit, one of a later commit that says where it came from, then two
    /// more of the root commit — whose details are not printed again — and an
    /// uncommitted line.
    fn porcelain() -> Vec<u8> {
        format!(
            "{ROOT} 1 1 2\nauthor Pitui Test\nauthor-mail <pitui@example.invalid>\nauthor-time 1709262000\nauthor-tz -0330\ncommitter Pitui Test\ncommitter-mail <pitui@example.invalid>\ncommitter-time 1709262000\ncommitter-tz -0330\nsummary Root: add a.txt and docs\nboundary\nfilename renamed.txt\n\tone\n{ROOT} 2 2\n\ttwo\n{LATER} 3 3 1\nauthor Pitui Test\nauthor-mail <pitui@example.invalid>\nauthor-time 1798294500\nauthor-tz +0800\ncommitter Pitui Test\ncommitter-mail <pitui@example.invalid>\ncommitter-time 1798294500\ncommitter-tz +0800\nsummary Add oddly named files\nprevious 24956e83045f0e5b4a076f0d0badd30c6b600097 renamed.txt\nfilename renamed.txt\n\tTHREE\n{ROOT} 4 4\n\tfour\n{ROOT} 5 5\n\tfive\n{ZERO} 6 6 1\nauthor Not Committed Yet\nauthor-mail <not.committed.yet>\nauthor-time 1798294600\nauthor-tz +0800\ncommitter Not Committed Yet\ncommitter-mail <not.committed.yet>\ncommitter-time 1798294600\ncommitter-tz +0800\nsummary Version of renamed.txt from 24956e83045f0e5b4a076f0d0badd30c6b600097\nprevious {LATER} renamed.txt\nfilename renamed.txt\n\tsix\n"
        )
        .into_bytes()
    }

    #[test]
    fn a_porcelain_answer_is_read_into_lines_and_commits() {
        let (lines, commits) = parse_porcelain(BLAME_COMMAND, &porcelain()).unwrap();
        assert_eq!(lines.len(), 6, "{}", flat(&lines));
        assert_eq!(commits.len(), 2, "{}", flat(&commits));
        assert_eq!(
            lines.iter().map(|line| line.number).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["one", "two", "THREE", "four", "five", "six"]
        );
        assert_eq!(
            lines.iter().map(|line| line.commit).collect::<Vec<_>>(),
            [Some(0), Some(0), Some(1), Some(0), Some(0), None],
            "{}",
            flat(&lines)
        );
        assert_eq!(
            lines.iter().map(|line| line.boundary).collect::<Vec<_>>(),
            [true, true, false, true, true, false],
            "{}",
            flat(&lines)
        );
        assert_eq!(
            lines[2].previous,
            Some((
                CommitHash("24956e83045f0e5b4a076f0d0badd30c6b600097".to_string()),
                "renamed.txt".to_string()
            )),
            "{}",
            flat(&lines[2])
        );
        // A root commit has no parent to come from.
        assert_eq!(lines[0].previous, None, "{}", flat(&lines[0]));
        assert_eq!(
            lines[5].previous,
            Some((CommitHash(LATER.to_string()), "renamed.txt".to_string())),
            "{}",
            flat(&lines[5])
        );
        let [root, later] = commits.as_slice() else {
            panic!("{}", flat(&commits));
        };
        assert_eq!(root.oid.0, ROOT, "{}", flat(&root));
        assert_eq!(root.short, "d6c7abbc", "{}", flat(&root));
        assert_eq!(root.author, "Pitui Test", "{}", flat(&root));
        assert_eq!(
            root.author_email,
            "pitui@example.invalid",
            "{}",
            flat(&root)
        );
        assert_eq!(root.subject, "Root: add a.txt and docs", "{}", flat(&root));
        assert_eq!(root.time, "2024-02-29T23:30:00-03:30", "{}", flat(&root));
        assert!(root.boundary, "{}", flat(&root));
        assert_eq!(later.time, "2026-12-26T22:15:00+08:00", "{}", flat(&later));
        assert!(!later.boundary, "{}", flat(&later));
    }

    #[test]
    fn a_group_that_does_not_hold_together_is_an_error() {
        let empty = parse_porcelain(BLAME_COMMAND, b"").unwrap();
        assert!(empty.0.is_empty() && empty.1.is_empty());
        let error = parse_porcelain(BLAME_COMMAND, format!("{ROOT} 1 1\n\tone\n").as_bytes());
        assert!(error.is_err(), "{}", flat(&error));
        let error = parse_porcelain(BLAME_COMMAND, format!("{ROOT} 2 2 1\nauthor x\nauthor-mail <x>\nauthor-time 1\nauthor-tz +0000\nsummary s\nfilename f\n\ttwo\n").as_bytes());
        assert!(error.is_err(), "{}", flat(&error));
        let error = parse_porcelain(BLAME_COMMAND, format!("{ROOT} 1 1 1\nauthor x\nauthor-mail <x>\nauthor-time 1\nauthor-tz +0000\nsummary s\nmystery line here\nfilename f\n\tone\n").as_bytes()).unwrap_err();
        assert!(error.stderr.contains("does not know"), "{}", flat(&error));
        let error = parse_porcelain(BLAME_COMMAND, "no-oid 1 1 1\nauthor x\nauthor-mail <x>\nauthor-time 1\nauthor-tz +0000\nsummary s\nfilename f\n\tone\n".as_bytes()).unwrap_err();
        assert!(
            error.stderr.contains("full 40 or 64 digit"),
            "{}",
            flat(&error)
        );
        let error = parse_porcelain(BLAME_COMMAND, format!("{ROOT} 1 1 1\nauthor x\nauthor-mail <x>\nauthor-time 1\nauthor-tz +0000\nsummary s\nfilename f\n").as_bytes()).unwrap_err();
        assert!(
            error.stderr.contains("without the line"),
            "{}",
            flat(&error)
        );
        let error = parse_porcelain(BLAME_COMMAND, format!("{ROOT} 1 1 1\nauthor x\nauthor-mail <x>\nauthor-time 1\nsummary s\nfilename f\n\tone\n").as_bytes()).unwrap_err();
        assert!(error.stderr.contains("author-tz"), "{}", flat(&error));
    }

    #[test]
    fn a_later_group_inherits_where_its_commit_came_from() {
        let bytes = format!(
            "{ROOT} 1 1 1\nauthor a\nauthor-mail <a>\nauthor-time 1\nauthor-tz +0000\ncommitter c\ncommitter-mail <c>\ncommitter-time 1\ncommitter-tz +0000\nsummary s\nprevious {LATER} old.txt\nfilename new.txt\n\tone\n{ROOT} 2 2\n\ttwo\n"
        );
        let (lines, commits) = parse_porcelain(BLAME_COMMAND, bytes.as_bytes()).unwrap();
        assert_eq!(commits.len(), 1, "{}", flat(&commits));
        assert_eq!(
            lines[1].previous,
            Some((CommitHash(LATER.to_string()), "old.txt".to_string())),
            "{}",
            flat(&lines)
        );
        assert_eq!(lines[1].commit, Some(0), "{}", flat(&lines));
    }

    #[test]
    fn times_are_formatted_in_the_authors_own_offset() {
        // 2024-02-29 23:30:00 −03:30, a leap day, is 2024-03-01 03:00:00 UTC.
        assert_eq!(iso_time(1_709_262_000, -210), "2024-02-29T23:30:00-03:30");
        assert_eq!(iso_time(1_709_262_000, 0), "2024-03-01T03:00:00+00:00");
        assert_eq!(iso_time(1_709_262_000, 330), "2024-03-01T08:30:00+05:30");
        assert_eq!(iso_time(1_709_262_000, 480), "2024-03-01T11:00:00+08:00");
        assert_eq!(iso_time(-1, 0), "1969-12-31T23:59:59+00:00");
        assert_eq!(iso_time(0, -60), "1969-12-31T23:00:00-01:00");
        assert_eq!(iso_time(951_782_400, 0), "2000-02-29T00:00:00+00:00");
    }

    #[test]
    fn time_zones_are_read() {
        assert_eq!(offset_minutes("+0800"), Some(480));
        assert_eq!(offset_minutes("-0330"), Some(-210));
        assert_eq!(offset_minutes("+0000"), Some(0));
        assert_eq!(offset_minutes("0800"), None);
        assert_eq!(offset_minutes("+8:00"), None);
        assert_eq!(offset_minutes("+08000"), None);
        assert_eq!(offset_minutes("+08ab"), None);
        assert_eq!(offset_minutes(""), None);
    }

    #[test]
    fn civil_dates_cross_leap_days_and_year_boundaries() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(19_783), (2024, 3, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(365), (1971, 1, 1));
    }

    #[test]
    fn lines_are_counted_the_way_git_blames_them() {
        assert_eq!(count_lines(b""), 0);
        assert_eq!(count_lines(b"a"), 1);
        assert_eq!(count_lines(b"a\n"), 1);
        assert_eq!(count_lines(b"a\r\nb\r\n"), 2);
        assert_eq!(count_lines(b"a\nb"), 2);
    }

    #[test]
    fn mail_is_unbracketed() {
        assert_eq!(mail(b"<pitui@example.invalid>"), b"pitui@example.invalid");
        assert_eq!(mail(b"plain"), b"plain");
        assert_eq!(mail(b"<leading"), b"<leading");
    }
}
