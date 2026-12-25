//! Discarding whole files from the working tree and restoring them from a
//! commit, with a copy of every byte either of them destroys.
//!
//! [`discard`] puts tracked paths back to the content the index holds and moves
//! untracked files out of the working tree; [`restore`] writes the content a
//! commit holds into the working tree, the index or both. Content that was
//! never committed exists nowhere but on disk — no reference and no reflog
//! entry holds it — so both read the bytes they are about to destroy and put
//! them into a directory the caller names before anything is written, and a
//! backup that cannot be written stops the request before anything is applied.
//! An untracked file is never deleted: it is moved into the backup directory
//! under the path Git reports for it, so a nested file stays nested and a
//! symlink stays a link.
//!
//! Each request gets a directory of its own: `<backup_dir>/<YYYYMMDD-HHMMSS>`
//! in UTC, with `-1`, `-2`, … appended while a backup of the same second is
//! already there, and a path's own directories below that. The client is
//! expected to name a backup directory for every request. Without one,
//! [`discard`] removes the untracked files it is asked to take away instead of
//! moving them, and neither function keeps a copy of the content it overwrites.
//!
//! The order is the safety: every path is checked first ([`check_paths`], then
//! what the index holds and what is on disk), then every backup is written, and
//! only then does the working tree change. A failure before the Git command
//! leaves the repository untouched, though a backup directory may exist by then
//! and, for untracked files, the ones before the failing path are already in
//! it. A Git failure after that leaves those moved files in the backup
//! directory as well: nothing is silently gone, but the request has to be
//! repeated to finish it.
//!
//! Tracked content goes back through `git checkout-index --force -z --stdin`,
//! the interface every Git version has: it copies the index entries into the
//! working tree without touching the index, which is what "discard my changes"
//! means, and it refuses an unmerged path rather than picking a stage. The
//! paths are the raw bytes Git reported itself, NUL-separated on stdin, so a
//! name with a space, a newline or `[brackets]` arrives unchanged and is never
//! read as a pattern or an option. [`restore`] reads its paths the same way
//! through `--pathspec-from-file=- --pathspec-file-nul`, which needs Git 2.25
//! or newer, and takes a full object id alone: the caller resolves names, so a
//! revision, a range or a path can never be read as the source.
//!
//! What a restore can overwrite: the working tree's bytes are backed up here,
//! the index's are not. An index entry is still in the object database after
//! it is replaced, and `HEAD` holds the last committed content, but content
//! that was staged and never committed has no other copy. A path the source
//! tree lacks and the index holds is removed to match the source, which is
//! Git's own default for `restore`, with its working-tree bytes in the backup;
//! a path Git does not know at all makes Git fail before anything changes.

use std::{
    collections::HashSet,
    ffi::OsString,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pitui_core::{CommitHash, GitPath};

use crate::GitFailure;

use super::{is_full_oid, run, run_git, writes::check_paths};

/// The command the refusals of [`discard`] name: the paths never reach Git, so
/// the display names the shape of the command alone.
const DISCARD_COMMAND: &str = "git --literal-pathspecs checkout-index --force -z --stdin";

/// The command the refusals of [`restore`] name, in the same way.
const RESTORE_COMMAND: &str =
    "git --literal-pathspecs restore --source=<commit> --pathspec-from-file=- --pathspec-file-nul";

/// How a refusal of [`discard`] ends: no Git command ran and the working tree
/// is as it was.
const NOTHING_DISCARDED: &str = "nothing was discarded";

/// How a refusal of [`restore`] ends.
const NOTHING_RESTORED: &str = "nothing was restored";

/// How many paths one index listing names. The paths are arguments there, and
/// Windows caps a command line at 32 767 characters, so a request with more
/// paths than that is read in batches rather than refused.
const INDEX_BATCH: usize = 100;

/// What a discard touches: tracked paths go back to their index content,
/// untracked files are moved away.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiscardRequest {
    /// Paths the index holds, whose working-tree content is replaced by it.
    pub tracked: Vec<GitPath>,
    /// Paths the index does not hold, whose files leave the working tree.
    pub untracked: Vec<GitPath>,
}

/// What [`discard`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscardReport {
    /// Tracked paths reset to the index.
    pub restored: usize,
    /// Untracked files moved into the backup.
    pub removed: usize,
    /// The directory the backups were written to (`<backup_dir>/<stamp>/…`),
    /// when a backup was made.
    pub backup: Option<PathBuf>,
    /// A sentence for a notice, for example `Discarded changes in 2 paths`.
    pub message: String,
}

/// Where a restore writes the content the source commit holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestoreTarget {
    /// The working tree alone; the index keeps what it holds.
    Worktree,
    /// The index alone; the files on disk keep what they hold.
    Index,
    /// The index and the working tree, as `git checkout <commit> -- <path>`
    /// would write them.
    Both,
}

/// What a restore is asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoreRequest {
    /// The commit the content comes from, named by a full object id: this
    /// boundary never takes a revision, a range or a path.
    pub source: CommitHash,
    /// The paths to write, as Git reports them.
    pub paths: Vec<GitPath>,
    /// Where the historical content goes.
    pub target: RestoreTarget,
}

/// What [`restore`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoreReport {
    /// Paths the request named.
    pub paths: usize,
    /// Where the content went, as it was asked for.
    pub target: RestoreTarget,
    /// The directory the backups were written to (`<backup_dir>/<stamp>/…`),
    /// when a backup was made.
    pub backup: Option<PathBuf>,
    /// A sentence for a notice, for example `Restored 2 paths from 1a2b3c4
    /// into the working tree`.
    pub message: String,
}

/// Takes the tracked paths of `request` back to the content the index holds and
/// moves its untracked files out of the working tree at `root`.
///
/// Every path is checked first ([`check_paths`]), a request without any path is
/// refused, and so is a path listed as untracked that the index holds — it has
/// changes to discard instead — or one missing from disk, and a path listed as
/// tracked that the index does not hold at all. The bytes of every file that
/// exists are then copied into `backup_dir`, the untracked files are moved
/// there, and `git checkout-index` writes the tracked content back in one run.
/// Without `backup_dir` the untracked files are removed and nothing is copied.
/// A failure reports the Git command that ran, or the one that never did.
pub fn discard(
    root: &Path,
    request: &DiscardRequest,
    backup_dir: Option<&Path>,
) -> Result<DiscardReport, GitFailure> {
    let mut named = request.tracked.clone();
    named.extend(request.untracked.iter().cloned());
    if named.is_empty() {
        return Err(GitFailure::new(
            DISCARD_COMMAND,
            format!("No path was selected; {NOTHING_DISCARDED}"),
        ));
    }
    check_paths(&named)?;
    // The index says which of the paths it holds, at any stage: a path asked for
    // as untracked must not be in it, and one asked for as tracked must be.
    let indexed = indexed_paths(root, &named)?;
    let mut tracked = Vec::with_capacity(request.tracked.len());
    for path in &request.tracked {
        if !indexed.contains(path.as_bytes()) {
            return Err(GitFailure::new(
                DISCARD_COMMAND,
                format!("\"{path}\" is not in the index; {NOTHING_DISCARDED}"),
            ));
        }
        // A tracked path with no file in the working tree is a deletion, which
        // `checkout-index` recreates; there are no bytes to keep for it.
        if let Some(file) = worktree_file(root, path, DISCARD_COMMAND, NOTHING_DISCARDED)? {
            tracked.push((path.clone(), file));
        }
    }
    let mut untracked = Vec::with_capacity(request.untracked.len());
    for path in &request.untracked {
        if indexed.contains(path.as_bytes()) {
            return Err(GitFailure::new(
                DISCARD_COMMAND,
                format!("\"{path}\" is tracked; discard its changes instead"),
            ));
        }
        let Some(file) = worktree_file(root, path, DISCARD_COMMAND, NOTHING_DISCARDED)? else {
            return Err(GitFailure::new(
                DISCARD_COMMAND,
                format!("\"{path}\" is missing from the working tree; {NOTHING_DISCARDED}"),
            ));
        };
        untracked.push((path.clone(), file));
    }

    // Everything checked out, so the backups come first and the working tree
    // changes only after they are written.
    let mut backup = Backup::new(backup_dir);
    if let Some(backup) = backup.as_mut() {
        for (path, file) in &tracked {
            let destination = backup.destination(DISCARD_COMMAND, path)?;
            copy_file(DISCARD_COMMAND, file, &destination)?;
        }
        for (path, file) in &untracked {
            let destination = backup.destination(DISCARD_COMMAND, path)?;
            move_file(DISCARD_COMMAND, file, &destination)?;
        }
    } else {
        for (_, file) in &untracked {
            fs::remove_file(file).map_err(|error| {
                GitFailure::new(
                    DISCARD_COMMAND,
                    format!("{} could not be removed: {error}", file.display()),
                )
            })?;
        }
    }
    if !request.tracked.is_empty() {
        run_git(
            root,
            [
                "--literal-pathspecs",
                "checkout-index",
                "--force",
                "-z",
                "--stdin",
            ],
            &[0],
            &nul_separated(&request.tracked),
        )?;
    }
    let restored = request.tracked.len();
    let removed = request.untracked.len();
    Ok(DiscardReport {
        restored,
        removed,
        backup: backup.and_then(|backup| backup.made().map(Path::to_path_buf)),
        message: discard_message(restored, removed),
    })
}

/// Writes the content `request.source` holds for its paths into the working
/// tree at `root`, into its index, or into both.
///
/// Every path passes [`check_paths`] first and a request without any path is
/// refused, as is a `source` that is not a full object id: the caller resolves
/// names, so this boundary never hands Git a revision. Where the working tree is
/// written, the bytes of every file that exists are copied into `backup_dir`
/// first, and a backup that cannot be written stops the request. `git restore`
/// then reads the paths as NUL-separated raw bytes from stdin under
/// `--literal-pathspecs`. A path Git does not know makes Git fail before
/// anything changes, and a path the source tree lacks is removed to match the
/// source; the backup stays on disk either way. A failure reports the Git
/// command that ran, or the one that never did.
pub fn restore(
    root: &Path,
    request: &RestoreRequest,
    backup_dir: Option<&Path>,
) -> Result<RestoreReport, GitFailure> {
    if request.paths.is_empty() {
        return Err(GitFailure::new(
            RESTORE_COMMAND,
            format!("No path was selected; {NOTHING_RESTORED}"),
        ));
    }
    check_paths(&request.paths)?;
    if !is_full_oid(&request.source.0) {
        return Err(GitFailure::new(
            RESTORE_COMMAND,
            format!(
                "Expected a full 40 or 64 digit commit id, got {:?}; no Git command was run",
                request.source.0
            ),
        ));
    }
    // Only the working tree has bytes that exist nowhere else; an index entry
    // is content Git still holds (see the module doc for what it does not).
    let mut backup = Backup::new(backup_dir);
    if matches!(
        request.target,
        RestoreTarget::Worktree | RestoreTarget::Both
    ) && let Some(backup) = backup.as_mut()
    {
        for path in &request.paths {
            // A path with no file in the working tree has nothing to keep.
            if let Some(file) = worktree_file(root, path, RESTORE_COMMAND, NOTHING_RESTORED)? {
                let destination = backup.destination(RESTORE_COMMAND, path)?;
                copy_file(RESTORE_COMMAND, &file, &destination)?;
            }
        }
    }

    let mut args = vec![
        OsString::from("--literal-pathspecs"),
        OsString::from("restore"),
        OsString::from(format!("--source={}", request.source.0)),
    ];
    for flag in request.target.flags() {
        args.push(OsString::from(flag));
    }
    args.extend([
        OsString::from("--pathspec-from-file=-"),
        OsString::from("--pathspec-file-nul"),
    ]);
    // A path Git does not know stops the whole command before anything is
    // written, and a path the source tree lacks is removed to match the source;
    // the backup above stays on disk in both cases.
    run_git(root, args, &[0], &nul_separated(&request.paths))?;

    Ok(RestoreReport {
        paths: request.paths.len(),
        target: request.target,
        backup: backup.and_then(|backup| backup.made().map(Path::to_path_buf)),
        message: restore_message(request.paths.len(), &request.source, request.target),
    })
}

impl RestoreTarget {
    /// The flags that tell `git restore` where to write.
    fn flags(self) -> &'static [&'static str] {
        match self {
            Self::Worktree => &["--worktree"],
            Self::Index => &["--staged"],
            Self::Both => &["--staged", "--worktree"],
        }
    }

    /// Where the content went, as a notice says it.
    fn label(self) -> &'static str {
        match self {
            Self::Worktree => "the working tree",
            Self::Index => "the index",
            Self::Both => "the index and the working tree",
        }
    }
}

/// The backup directory of one request, created when the first byte is written
/// into it: a request that destroys nothing leaves no empty directory behind.
struct Backup {
    /// `<backup_dir>/<stamp>`, a name no earlier backup holds.
    dir: PathBuf,
    /// Whether anything was written, which is what the report answers.
    written: bool,
}

impl Backup {
    /// Where this request keeps its backups, `None` when the caller named no
    /// directory and the content it destroys is simply destroyed.
    fn new(backup_dir: Option<&Path>) -> Option<Self> {
        let dir = fresh_dir(backup_dir?);
        Some(Self {
            dir,
            written: false,
        })
    }

    /// The file the bytes of `path` are kept in: the path as Git reports it,
    /// below the directory of this request, which is created here together with
    /// every directory the path needs.
    fn destination(&mut self, shown: &str, path: &GitPath) -> Result<PathBuf, GitFailure> {
        let file = self.dir.join(path.to_os_string());
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                GitFailure::new(
                    shown,
                    format!(
                        "The backup directory {} could not be created: {error}",
                        parent.display()
                    ),
                )
            })?;
        }
        self.written = true;
        Ok(file)
    }

    /// The directory of this request once anything was written into it.
    fn made(&self) -> Option<&Path> {
        self.written.then_some(self.dir.as_path())
    }
}

/// The directory of this request, named after the UTC time it runs at.
fn fresh_dir(backup_dir: &Path) -> PathBuf {
    unused_dir(backup_dir, &stamp(SystemTime::now()))
}

/// `<backup_dir>/<name>`, or the same with `-1`, `-2`, … appended while a
/// backup of that name is already there.
fn unused_dir(backup_dir: &Path, name: &str) -> PathBuf {
    let mut dir = backup_dir.join(name);
    let mut earlier = 0;
    while fs::symlink_metadata(&dir).is_ok() {
        earlier += 1;
        dir = backup_dir.join(format!("{name}-{earlier}"));
    }
    dir
}

/// `time` as `YYYYMMDD-HHMMSS` in UTC: reading the name needs no time zone, and
/// the names sort in the order the backups were made.
fn stamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (year, month, day) = civil_from_days(seconds / 86_400);
    let of_day = seconds % 86_400;
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        of_day / 3_600,
        of_day % 3_600 / 60,
        of_day % 60
    )
}

/// The calendar date of a day count since the Unix epoch, from the days of the
/// 400-year cycle the Gregorian calendar repeats in.
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let days = days + 719_468;
    let era = days / 146_097;
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    year += u64::from(month <= 2);
    (year, month, day)
}

/// The paths of `paths` that the index holds, at any stage, read in batches
/// because `git ls-files` takes its pathspecs as arguments and a command line
/// can only be so long. Every path is its own `:(literal)` pathspec, so
/// `a[b].txt` names that file and nothing matching a pattern.
fn indexed_paths(root: &Path, paths: &[GitPath]) -> Result<HashSet<Vec<u8>>, GitFailure> {
    let mut indexed = HashSet::new();
    for batch in paths.chunks(INDEX_BATCH) {
        let mut args = vec![
            OsString::from("ls-files"),
            OsString::from("-z"),
            OsString::from("--stage"),
            OsString::from("--"),
        ];
        for path in batch {
            args.push(literal(path));
        }
        let output = run(root, args)?;
        for record in output.stdout.split(|byte| *byte == 0) {
            if !record.is_empty()
                && let Some(name) = record_name(record)
            {
                indexed.insert(name.to_vec());
            }
        }
    }
    Ok(indexed)
}

/// The pathspec of `path` with the magic that keeps `*`, `?`, `[` and `\` of a
/// file name literal, as `patch` builds it too.
fn literal(path: &GitPath) -> OsString {
    let mut pathspec = OsString::from(":(literal)");
    pathspec.push(path.to_os_string());
    pathspec
}

/// The path of one `git ls-files --stage` record: `<mode> <oid> <stage>`, a
/// tab, then the path as Git stores it.
fn record_name(record: &[u8]) -> Option<&[u8]> {
    let tab = record.iter().position(|byte| *byte == b'\t')?;
    Some(&record[tab + 1..])
}

/// The file of `path` in the working tree at `root`, `None` when the working
/// tree has no such file. Anything but a regular file or a symlink is refused:
/// a directory is not something a whole-file request could put back.
fn worktree_file(
    root: &Path,
    path: &GitPath,
    shown: &str,
    nothing: &str,
) -> Result<Option<PathBuf>, GitFailure> {
    let file = root.join(path.to_os_string());
    let metadata = match fs::symlink_metadata(&file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(GitFailure::new(
                shown,
                format!("\"{path}\" could not be read: {error}; {nothing}"),
            ));
        }
    };
    // `symlink_metadata` does not follow a link, so a link is a file type here
    // rather than a file.
    if !metadata.is_file() && !metadata.file_type().is_symlink() {
        return Err(GitFailure::new(
            shown,
            format!("\"{path}\" is not a file in the working tree; {nothing}"),
        ));
    }
    Ok(Some(file))
}

/// Copies the bytes of `file` to `destination`: a regular file as it is, with
/// its permission bits, and a symlink as a link again.
fn copy_file(shown: &str, file: &Path, destination: &Path) -> Result<(), GitFailure> {
    let metadata = fs::symlink_metadata(file).map_err(|error| {
        GitFailure::new(
            shown,
            format!("{} could not be read: {error}", file.display()),
        )
    })?;
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(file).map_err(|error| {
            GitFailure::new(
                shown,
                format!("{} could not be read as a symlink: {error}", file.display()),
            )
        })?;
        return write_link(shown, &target, destination);
    }
    fs::copy(file, destination).map_err(|error| {
        GitFailure::new(
            shown,
            format!(
                "{} could not be copied into the backup directory: {error}",
                file.display()
            ),
        )
    })?;
    Ok(())
}

/// Moves `file` to `destination`, a symlink as the link it is. A rename is one
/// step and touches no byte; where the backup is on another device that is not
/// possible, so the bytes are copied and the original removed instead.
fn move_file(shown: &str, file: &Path, destination: &Path) -> Result<(), GitFailure> {
    match fs::rename(file, destination) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() != ErrorKind::CrossesDevices => {
            return Err(GitFailure::new(
                shown,
                format!(
                    "{} could not be moved into the backup directory: {error}",
                    file.display()
                ),
            ));
        }
        Err(_) => {}
    }
    let metadata = fs::symlink_metadata(file).map_err(|error| {
        GitFailure::new(
            shown,
            format!("{} could not be read: {error}", file.display()),
        )
    })?;
    if metadata.file_type().is_symlink() {
        let target = fs::read_link(file).map_err(|error| {
            GitFailure::new(
                shown,
                format!("{} could not be read as a symlink: {error}", file.display()),
            )
        })?;
        write_link(shown, &target, destination)?;
    } else {
        fs::copy(file, destination).map_err(|error| {
            GitFailure::new(
                shown,
                format!(
                    "{} could not be copied into the backup directory: {error}",
                    file.display()
                ),
            )
        })?;
    }
    fs::remove_file(file).map_err(|error| {
        GitFailure::new(
            shown,
            format!(
                "{} was copied into the backup directory but not removed: {error}",
                file.display()
            ),
        )
    })
}

/// Recreates `target` as a symlink at `destination`.
#[cfg(unix)]
fn write_link(shown: &str, target: &Path, destination: &Path) -> Result<(), GitFailure> {
    std::os::unix::fs::symlink(target, destination).map_err(|error| {
        GitFailure::new(
            shown,
            format!(
                "{} could not be written as a symlink: {error}",
                destination.display()
            ),
        )
    })
}

/// Keeps the path a link names as the content of a file, where a link cannot be
/// made: the backup then says what the link pointed at instead of being one.
#[cfg(not(unix))]
fn write_link(shown: &str, target: &Path, destination: &Path) -> Result<(), GitFailure> {
    fs::write(destination, target.as_os_str().as_encoded_bytes()).map_err(|error| {
        GitFailure::new(
            shown,
            format!("{} could not be written: {error}", destination.display()),
        )
    })
}

/// The raw bytes of `paths` for Git to read: one NUL-terminated entry each,
/// exactly as Git reported them.
fn nul_separated(paths: &[GitPath]) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    input
}

fn discard_message(restored: usize, removed: usize) -> String {
    match (restored, removed) {
        (0, removed) => format!("Removed {removed} untracked file{}", plural(removed)),
        (restored, 0) => format!("Discarded changes in {restored} path{}", plural(restored)),
        (restored, removed) => format!(
            "Discarded changes in {restored} path{} and removed {removed} untracked file{}",
            plural(restored),
            plural(removed)
        ),
    }
}

fn restore_message(paths: usize, source: &CommitHash, target: RestoreTarget) -> String {
    format!(
        "Restored {} path{} from {} into {}",
        paths,
        plural(paths),
        seven(&source.0),
        target.label()
    )
}

/// The first seven digits of an object id, the length Git's own short ids start
/// at; a full id is what was checked, so there are always seven to take.
fn seven(oid: &str) -> &str {
    oid.get(..7).unwrap_or(oid)
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn path(text: &str) -> GitPath {
        GitPath::from(text)
    }

    fn at(seconds: u64) -> String {
        stamp(UNIX_EPOCH + Duration::from_secs(seconds))
    }

    #[test]
    fn a_stamp_names_the_utc_time_and_sorts_in_time_order() {
        assert_eq!(at(0), "19700101-000000");
        // The leap day of 2000, and the billenium.
        assert_eq!(at(951_782_400), "20000229-000000");
        assert_eq!(at(1_000_000_000), "20010909-014640");
        assert_eq!(at(1_234_567_890), "20090213-233130");
        // The end of a day belongs to the day that is ending.
        assert_eq!(at(86_399), "19700101-235959");
        assert_eq!(at(86400), "19700102-000000");
        // A clock before the epoch still names a day rather than failing.
        assert_eq!(
            stamp(UNIX_EPOCH - Duration::from_secs(1)),
            "19700101-000000"
        );
        assert!(at(2_000_000_000) > at(1_000_000_000));
    }

    #[test]
    fn an_unused_directory_appends_a_count_to_a_taken_name() {
        let temp = tempfile::tempdir().unwrap();
        // A name nothing holds is the name; a file of that name counts as taken
        // too, not only a directory.
        assert_eq!(
            unused_dir(temp.path(), "20000101-000000"),
            temp.path().join("20000101-000000")
        );
        fs::write(temp.path().join("20000101-000000"), "taken").unwrap();
        assert_eq!(
            unused_dir(temp.path(), "20000101-000000"),
            temp.path().join("20000101-000000-1")
        );
        fs::create_dir(temp.path().join("20000101-000000-1")).unwrap();
        assert_eq!(
            unused_dir(temp.path(), "20000101-000000"),
            temp.path().join("20000101-000000-2")
        );
        // A backup directory that is itself a file names a path below it and
        // leaves the failure to the moment it is created.
        assert_eq!(
            unused_dir(&temp.path().join("20000101-000000"), "20000101-000000"),
            temp.path().join("20000101-000000").join("20000101-000000")
        );
    }

    #[test]
    fn a_backup_reports_its_directory_once_anything_was_written() {
        let temp = tempfile::tempdir().unwrap();
        assert!(Backup::new(None).is_none());

        let mut backup = Backup::new(Some(temp.path())).unwrap();
        let dir = backup.dir.clone();
        // A request that destroys nothing leaves no empty directory behind.
        assert_eq!(backup.made(), None);
        let destination = backup
            .destination(DISCARD_COMMAND, &path("sub/dir/file.txt"))
            .unwrap();
        assert_eq!(backup.made(), Some(dir.as_path()));
        // The directory of the request sits in the one the caller named and is
        // named after the moment it ran.
        assert_eq!(dir.parent(), Some(temp.path()));
        assert_eq!(dir.file_name().unwrap().to_string_lossy().len(), 15);
        // The directories the path needs are there, the file itself is not:
        // that is what the caller writes.
        assert_eq!(destination, dir.join("sub/dir/file.txt"));
        assert!(!destination.exists());
        assert!(destination.parent().unwrap().is_dir());
    }

    #[test]
    fn a_backup_directory_that_cannot_be_created_fails_the_destination() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("not-a-directory");
        fs::write(&file, "a file").unwrap();

        let mut backup = Backup::new(Some(&file)).unwrap();
        let failure = backup
            .destination(DISCARD_COMMAND, &path("a.txt"))
            .unwrap_err();
        assert_eq!(failure.command, DISCARD_COMMAND);
        assert!(
            failure.stderr.starts_with("The backup directory ")
                && failure.stderr.contains("could not be created"),
            "{}",
            failure.stderr
        );
        // Nothing was written, so a later request does not report a backup.
        assert_eq!(backup.made(), None);
    }

    #[test]
    fn a_record_names_the_path_after_the_tab() {
        assert_eq!(
            record_name(b"100644 4cdb2265d30204be5463b38174b2e8e717982405 0\tsub/f.txt"),
            Some(&b"sub/f.txt"[..])
        );
        // A conflicted path is listed once per stage, and a tab of a file name
        // is not the one that separates the fields.
        assert_eq!(
            record_name(b"100644 ab 2\ta\tb.txt"),
            Some(&b"a\tb.txt"[..])
        );
        assert_eq!(record_name(b"100644 ab 0"), None);
        assert_eq!(record_name(b""), None);
    }

    #[test]
    fn paths_reach_git_as_nul_terminated_raw_bytes() {
        assert_eq!(
            nul_separated(&[path("a b.txt"), GitPath::from_bytes(b"c\xe9.txt".to_vec())]),
            b"a b.txt\0c\xe9.txt\0"
        );
        assert_eq!(nul_separated(&[]), Vec::<u8>::new());
    }

    #[test]
    fn a_literal_pathspec_keeps_pattern_characters_of_a_name() {
        assert_eq!(
            literal(&path("a[b].txt")),
            OsString::from(":(literal)a[b].txt")
        );
    }

    #[test]
    fn targets_name_their_flags_and_where_the_content_went() {
        assert_eq!(RestoreTarget::Worktree.flags(), ["--worktree"]);
        assert_eq!(RestoreTarget::Index.flags(), ["--staged"]);
        assert_eq!(RestoreTarget::Both.flags(), ["--staged", "--worktree"]);
        assert_eq!(RestoreTarget::Worktree.label(), "the working tree");
        assert_eq!(RestoreTarget::Index.label(), "the index");
        assert_eq!(
            RestoreTarget::Both.label(),
            "the index and the working tree"
        );
    }

    #[test]
    fn messages_count_paths_and_untracked_files() {
        assert_eq!(discard_message(2, 0), "Discarded changes in 2 paths");
        assert_eq!(discard_message(1, 0), "Discarded changes in 1 path");
        assert_eq!(discard_message(0, 1), "Removed 1 untracked file");
        assert_eq!(discard_message(0, 3), "Removed 3 untracked files");
        assert_eq!(
            discard_message(1, 2),
            "Discarded changes in 1 path and removed 2 untracked files"
        );

        let source = CommitHash("1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b".into());
        assert_eq!(
            restore_message(2, &source, RestoreTarget::Worktree),
            "Restored 2 paths from 1a2b3c4 into the working tree"
        );
        assert_eq!(
            restore_message(1, &source, RestoreTarget::Index),
            "Restored 1 path from 1a2b3c4 into the index"
        );
        assert_eq!(
            restore_message(3, &source, RestoreTarget::Both),
            "Restored 3 paths from 1a2b3c4 into the index and the working tree"
        );
    }
}
