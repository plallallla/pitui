//! The patch of one file between two ends of a comparison.
//!
//! [`patch`] asks Git for a single file's unified diff and nothing else: no
//! shell, no external diff and no textconv however the repository is
//! configured, and never more than [`MAX_PATCH_BYTES`] of output. [`file_sizes`]
//! reads how large the file is on each end, which the view can show without
//! loading the patch at all. For a path that is not in the index, which Git's
//! diff never lists at all, [`untracked_patch`] synthesizes the same shape from
//! the working tree.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    path::{Component, Path},
    process::Stdio,
    thread,
};

use pitui_core::GitPath;

use crate::{GitFailure, display_command};

use super::{
    DiffEnd, MAX_STDERR_BYTES, compare, empty_tree, git_command, is_full_oid, lossy, read_capped,
    revision, run, strip_newline,
};

/// How many context lines a patch shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PatchContext {
    /// The lines Git keeps around each change.
    Lines(usize),
    /// The whole file, so one change reads in the context of all of it.
    WholeFile,
}

impl PatchContext {
    /// The `--unified` value that asks for this many lines.
    fn unified(self) -> usize {
        match self {
            Self::Lines(lines) => lines,
            Self::WholeFile => WHOLE_FILE_CONTEXT,
        }
    }
}

/// What a patch shows beyond which ends are compared.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PatchOptions {
    pub context: PatchContext,
    /// Whitespace differences are left out, as `git diff -w` leaves them.
    pub ignore_space: bool,
}

impl Default for PatchOptions {
    fn default() -> Self {
        Self {
            context: PatchContext::Lines(3),
            ignore_space: false,
        }
    }
}

/// One file's patch as text, to be parsed by the UI with
/// `pitui_core::diff::parse_file_patch`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PatchText {
    /// Raw unified diff, `--no-color`; bytes that are not UTF-8 are replaced.
    /// Empty when the path does not differ.
    pub text: String,
    /// Git reported binary content (`Binary files … differ` / `GIT binary patch`).
    pub binary: bool,
    /// Output stopped at the byte limit; `text` is a prefix and must not be
    /// shown as complete.
    pub truncated: bool,
    /// Byte sizes of the old and the new blob where they can be known cheaply
    /// (see [`file_sizes`]).
    pub old_size: Option<u64>,
    pub new_size: Option<u64>,
}

/// Offset basis and prime of the 64-bit FNV-1a hash [`fingerprint`] computes.
const FNV_OFFSET_BASIS: u64 = 14695981039346656037;
const FNV_PRIME: u64 = 1099511628211;

/// FNV-1a of `bytes`: the value a view hands back with a line selection so an
/// apply can tell the patch on disk is no longer the one that was shown. It
/// fingerprints text, not content — a hash of the bytes as printed, which is
/// cheap, stable across runs, and enough to answer "did this file change since".
pub fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

impl PatchText {
    /// FNV-1a of `text`; the value the view hands back in a `SelectionRequest` so
    /// an apply can tell the file changed since.
    pub fn fingerprint(&self) -> u64 {
        fingerprint(self.text.as_bytes())
    }
}

/// Patch limit: the diff view degrades to a notice above this.
pub const MAX_PATCH_BYTES: usize = 8 * 1024 * 1024;

/// Context [`PatchContext::WholeFile`] asks Git for. Git clamps context to the
/// length of the file, so any file becomes a single hunk, while a value near
/// `u32::MAX` overflows Git's hunk arithmetic and prints a broken header.
const WHOLE_FILE_CONTEXT: usize = 1_000_000;

/// The mode Git reports for a working-tree file that is not executable.
const REGULAR_FILE_MODE: u32 = 0o100644;
/// The mode Git reports for a working-tree file with an executable bit.
#[cfg(unix)]
const EXECUTABLE_FILE_MODE: u32 = 0o100755;
/// The mode Git reports for a symlink, whose blob holds the path it names.
const SYMLINK_MODE: u32 = 0o120000;

/// `\ No newline at end of file`, printed after a last line the file does not
/// end with a newline.
const NO_NEWLINE_MARKER: &str = "\\ No newline at end of file";

/// Git calls content binary when a NUL byte occurs among its first 8000 bytes.
const BINARY_PROBE_BYTES: usize = 8000;

/// The patch of `path` from `base` to `target` inside `root`, cut at
/// [`MAX_PATCH_BYTES`]. The ends are the ones [`compare`] accepts; the index and
/// the working tree are read by Git exactly as it reads them for a comparison,
/// and a rename is followed to its old name.
pub fn patch(
    root: &Path,
    base: &DiffEnd,
    target: &DiffEnd,
    path: &GitPath,
    options: &PatchOptions,
) -> Result<PatchText, GitFailure> {
    patch_with_limit(root, base, target, path, options, MAX_PATCH_BYTES)
}

/// [`patch`] with a byte limit of its own.
pub fn patch_with_limit(
    root: &Path,
    base: &DiffEnd,
    target: &DiffEnd,
    path: &GitPath,
    options: &PatchOptions,
    limit: usize,
) -> Result<PatchText, GitFailure> {
    refuse(base, target)?;
    let mut diff = diff_output(root, base, target, &[path], options, limit)?;
    // Git pairs a rename only when both of its names are in the pathspec, so
    // the file list of the whole comparison is where the old name comes from.
    let old_path = if diff.is_added() {
        rename_source(root, base, target, path)?
    } else {
        None
    };
    if let Some(old_path) = &old_path {
        diff = diff_output(root, base, target, &[path, old_path], options, limit)?;
    }
    let (old_size, new_size) = sizes(root, base, target, path, old_path.as_ref())?;
    let binary = diff.is_binary();
    let truncated = diff.exceeded;
    let text = diff.text();
    Ok(PatchText {
        text,
        binary,
        truncated,
        old_size,
        new_size,
    })
}

/// Byte sizes of `path` on each end: `None` when that side lacks the file. A
/// working-tree size comes from the file system (a symlink is as long as the
/// path it names), an index size from `git ls-files -s` and `git cat-file -s`,
/// and any other from `git ls-tree -l` on the revision that end names.
pub fn file_sizes(
    root: &Path,
    base: &DiffEnd,
    target: &DiffEnd,
    path: &GitPath,
) -> Result<(Option<u64>, Option<u64>), GitFailure> {
    sizes(root, base, target, path, None)
}

/// The patch of an untracked file, cut at [`MAX_PATCH_BYTES`].
///
/// The counterpart of [`patch`] for a path Git's diff prints nothing about
/// because the index does not hold it yet.
pub fn untracked(root: &Path, path: &GitPath) -> Result<PatchText, GitFailure> {
    untracked_patch(root, path, MAX_PATCH_BYTES)
}

/// The patch of an untracked file with a byte limit of its own: the whole file
/// as an addition, read from the working tree because Git's diff never lists a
/// path that is not in the index. Cut at `limit` bytes on a line boundary like
/// [`patch_with_limit`], with the hunk header still naming the number of lines
/// actually emitted; binary by Git's rule (a NUL byte among the first 8000
/// bytes), a symlink (Unix) is a 120000 mode whose content is the path it
/// names, and an executable keeps mode 100755. An empty file is a patch without
/// hunks, as Git prints it.
pub fn untracked_patch(root: &Path, path: &GitPath, limit: usize) -> Result<PatchText, GitFailure> {
    let shown = format!("read {}", path);
    refuse_outside_worktree(&shown, path)?;
    let file = root.join(path.to_os_string());
    let metadata = fs::symlink_metadata(&file)
        .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    let (bytes, cut, mode, size) = if metadata.file_type().is_symlink() {
        let target = fs::read_link(&file)
            .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
        (
            link_bytes(&target),
            false,
            SYMLINK_MODE,
            target.as_os_str().len() as u64,
        )
    } else if metadata.is_file() {
        // Reading stops once the patch can hold no more of the file, so a
        // working tree of any size costs neither the memory nor the time a
        // full read would.
        let mut opened = fs::File::open(&file)
            .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
        let (bytes, cut) = read_up_to(&mut opened, read_cap(path, limit))
            .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
        (bytes, cut, worktree_mode(&metadata), metadata.len())
    } else {
        return Err(GitFailure::new(
            shown,
            format!("{path} is not a file whose patch can be shown"),
        ));
    };

    let binary = bytes[..bytes.len().min(BINARY_PROBE_BYTES)].contains(&0);
    let name = path.as_str();
    let head =
        format!("diff --git a/{name} b/{name}\nnew file mode {mode:o}\nindex 0000000..0000000");
    let (text, truncated) = if binary {
        fit_lines(
            &[head, format!("Binary files /dev/null and b/{name} differ")],
            limit,
        )
    } else if bytes.is_empty() {
        // An empty file is a patch without hunks, so Git prints no `---`/`+++`
        // pair for it either.
        fit_lines(&[head], limit)
    } else {
        let header = [head, String::from("--- /dev/null"), format!("+++ b/{name}")];
        addition_patch(&header, &bytes, cut, limit)
    };

    Ok(PatchText {
        text: lossy(&text),
        binary,
        truncated,
        old_size: None,
        new_size: Some(size),
    })
}

/// Refuses a path that would read outside the worktree root: a `..` component
/// climbs out of it and an absolute path replaces it outright. The paths of a
/// comparison need no such check because Git resolves them inside the
/// repository, but this patch reads the file system directly.
pub(super) fn refuse_outside_worktree(shown: &str, path: &GitPath) -> Result<(), GitFailure> {
    let inside = Path::new(&path.to_os_string())
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    if inside {
        return Ok(());
    }
    Err(GitFailure::new(
        shown,
        format!("{path} does not name a file inside the worktree"),
    ))
}

/// The mode Git reports for a working-tree file: an executable keeps 100755.
#[cfg(unix)]
fn worktree_mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o111 == 0 {
        REGULAR_FILE_MODE
    } else {
        EXECUTABLE_FILE_MODE
    }
}

#[cfg(not(unix))]
fn worktree_mode(_metadata: &fs::Metadata) -> u32 {
    REGULAR_FILE_MODE
}

/// The raw bytes of the path a symlink names, which is what Git stores as the
/// content of a symlink blob.
#[cfg(unix)]
fn link_bytes(target: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn link_bytes(target: &Path) -> Vec<u8> {
    target.to_string_lossy().into_owned().into_bytes()
}

/// Bytes of the working-tree file the patch can ever need: the header is at
/// worst two paths and fixed lines wide, the hunk header and the end-of-file
/// marker are bounded too, and binary detection wants the first 8000 bytes.
fn read_cap(path: &GitPath, limit: usize) -> usize {
    limit
        .saturating_add(2 * path.as_bytes().len())
        .saturating_add(256)
        .max(BINARY_PROBE_BYTES + 1)
}

/// The patch of a non-empty text file: the header lines plus one hunk that adds
/// the whole `bytes` of the file, cut at `limit` bytes on a line boundary with
/// the hunk header still naming the number of lines actually emitted. `cut`
/// says the bytes came from a longer file, so the last one may be incomplete
/// and the file may hold more lines.
fn addition_patch(header: &[String], bytes: &[u8], cut: bool, limit: usize) -> (Vec<u8>, bool) {
    let mut segments: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    // A trailing newline leaves an empty segment behind, and a read that
    // stopped inside the file leaves a line it may have cut in half; neither is
    // a line of the file. The marker is only honest about a file this read has
    // seen to the end of.
    let ends_with_newline = !cut && bytes.ends_with(b"\n");
    if ends_with_newline || cut {
        segments.pop();
    }
    let count = segments.len();
    // Bytes of the first `lines` body lines, the `+` and the newline included.
    let mut cumulative = Vec::with_capacity(count + 1);
    cumulative.push(0);
    let mut total = 0;
    for segment in &segments {
        total += segment.len() + 2;
        cumulative.push(total);
    }
    let header_cost: usize = header.iter().map(|line| line.len() + 1).sum();
    // The most lines that fit behind the header, the hunk header and, when the
    // file itself ends without a newline, the marker that says so.
    let emitted = (0..=count).rev().find(|lines| {
        let mut cost = header_cost + hunk_header(*lines).len() + 1 + cumulative[*lines];
        if *lines == count && !ends_with_newline {
            cost += NO_NEWLINE_MARKER.len() + 1;
        }
        cost <= limit
    });
    let Some(emitted) = emitted else {
        // Not even the hunk header fits behind the header; the header alone is
        // cut at a line boundary.
        return (fit_lines(header, limit).0, true);
    };
    if emitted == 0 {
        // The header fits, but not one line of content behind it.
        return (fit_lines(header, limit).0, true);
    }
    let mut lines: Vec<Vec<u8>> = header.iter().map(|line| line.as_bytes().to_vec()).collect();
    lines.push(hunk_header(emitted).into_bytes());
    for segment in &segments[..emitted] {
        let mut line = Vec::with_capacity(segment.len() + 1);
        line.push(b'+');
        line.extend_from_slice(segment);
        lines.push(line);
    }
    if emitted == count && !ends_with_newline {
        lines.push(NO_NEWLINE_MARKER.as_bytes().to_vec());
    }
    // The cost of every prefix of these lines is within the limit, so only the
    // file holding more lines than this can leave the patch truncated.
    let (text, dropped) = fit_lines(&lines, limit);
    (text, dropped || emitted < count || cut)
}

/// The hunk header of an addition from an empty side, with the count Git only
/// prints when it is not one: `@@ -0,0 +1 @@`.
fn hunk_header(lines: usize) -> String {
    if lines == 1 {
        String::from("@@ -0,0 +1 @@")
    } else {
        format!("@@ -0,0 +1,{lines} @@")
    }
}

/// Joins `lines` with newlines and a trailing newline, keeping only the whole
/// lines that fit in `limit` bytes, and reports whether any were dropped.
fn fit_lines<B: AsRef<[u8]>>(lines: &[B], limit: usize) -> (Vec<u8>, bool) {
    let mut text = Vec::new();
    for line in lines {
        let line = line.as_ref();
        if text.len() + line.len() + 1 > limit {
            return (text, true);
        }
        text.extend_from_slice(line);
        text.push(b'\n');
    }
    (text, false)
}

/// [`file_sizes`] with the old name of a rename the caller already resolved, so
/// the file list of a comparison is read at most once per patch.
fn sizes(
    root: &Path,
    base: &DiffEnd,
    target: &DiffEnd,
    path: &GitPath,
    old_path: Option<&GitPath>,
) -> Result<(Option<u64>, Option<u64>), GitFailure> {
    let old_size = match old_path {
        Some(old_path) => end_size(root, base, old_path)?,
        // A base without the new name may still hold the file a rename moved.
        None => match end_size(root, base, path)? {
            Some(size) => Some(size),
            None => match rename_source(root, base, target, path)? {
                Some(old_path) => end_size(root, base, &old_path)?,
                None => None,
            },
        },
    };
    Ok((old_size, end_size(root, target, path)?))
}

/// Refuses the ends [`compare`] refuses, before any Git process is spawned.
fn refuse(base: &DiffEnd, target: &DiffEnd) -> Result<(), GitFailure> {
    if is_comparable(base, target) {
        return Ok(());
    }
    Err(GitFailure::new(
        "git diff --unified=<context> <base> <target> -- <path>",
        format!("{base:?} cannot be the left end of a comparison against {target:?}"),
    ))
}

/// Whether Git can diff `base` against `target`: the index and the working tree
/// are targets, except for the index against the working tree.
fn is_comparable(base: &DiffEnd, target: &DiffEnd) -> bool {
    !matches!(base, DiffEnd::Worktree)
        && !matches!((base, target), (DiffEnd::Index, DiffEnd::Index))
}

/// The name a rename brought `path` to, from the file list of the whole
/// comparison: a diff that names one path reports a rename as an addition.
fn rename_source(
    root: &Path,
    base: &DiffEnd,
    target: &DiffEnd,
    path: &GitPath,
) -> Result<Option<GitPath>, GitFailure> {
    if !is_comparable(base, target) {
        return Ok(None);
    }
    let comparison = compare(root, base, target)?;
    Ok(comparison
        .files
        .into_iter()
        .find(|file| file.path == *path)
        .and_then(|file| file.old_path))
}

/// Runs the `git diff` of `paths` and keeps at most `limit` bytes of it.
fn diff_output(
    root: &Path,
    base: &DiffEnd,
    target: &DiffEnd,
    paths: &[&GitPath],
    options: &PatchOptions,
    limit: usize,
) -> Result<DiffOutput, GitFailure> {
    let mut args = vec![
        OsString::from("diff"),
        // Repository configuration names programs Git would otherwise run.
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        // `diff.noprefix` and `diff.mnemonicPrefix` would move the paths the
        // patch is read by.
        OsString::from("--src-prefix=a/"),
        OsString::from("--dst-prefix=b/"),
        OsString::from("--no-color"),
        OsString::from("--find-renames"),
        OsString::from(format!("--unified={}", options.context.unified())),
    ];
    if options.ignore_space {
        args.push(OsString::from("--ignore-all-space"));
    }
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
    // Everything after `--` is a path, so a file named `-x.txt` stays one.
    args.push(OsString::from("--"));
    for path in paths {
        args.push(pathspec(path));
    }
    read_diff(root, &args, limit)
}

/// The pathspec of `path` with the magic that keeps `*`, `?`, `[` and `\` of a
/// file name literal; `--literal-pathspecs` is a global option, which Git
/// rejects after `diff`.
pub(super) fn pathspec(path: &GitPath) -> OsString {
    let mut pathspec = OsString::from(":(literal)");
    pathspec.push(path.to_os_string());
    pathspec
}

/// Byte size of `path` on one end of a comparison.
fn end_size(root: &Path, end: &DiffEnd, path: &GitPath) -> Result<Option<u64>, GitFailure> {
    if let Some(revision) = tree_of(root, end)? {
        return tree_size(root, &revision, path);
    }
    if *end == DiffEnd::Index {
        index_size(root, path)
    } else {
        // The file on disk is the truth here, and no Git process is needed.
        Ok(worktree_size(&root.join(path.to_os_string())))
    }
}

/// The tree an end is read through, for every end but the index and the
/// working tree.
pub(super) fn tree_of(root: &Path, end: &DiffEnd) -> Result<Option<OsString>, GitFailure> {
    Ok(match end {
        DiffEnd::EmptyTree => Some(empty_tree(root)?),
        DiffEnd::Commit(_) | DiffEnd::Stash(_) => revision(end),
        DiffEnd::Index | DiffEnd::Worktree => None,
    })
}

/// Size of the file on disk, `None` when it is missing.
fn worktree_size(path: &Path) -> Option<u64> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        // Git stores a symlink as the path it names, so that path's length is
        // its size, not the length of what it points at.
        let target = fs::read_link(path).ok()?;
        return Some(target.as_os_str().len() as u64);
    }
    // A directory is not a file the diff view could show a size for.
    metadata.is_file().then_some(metadata.len())
}

/// Size of `path` in the index, `None` while the path is untracked.
fn index_size(root: &Path, path: &GitPath) -> Result<Option<u64>, GitFailure> {
    let mut args = vec![
        OsString::from("ls-files"),
        OsString::from("-z"),
        OsString::from("-s"),
    ];
    args.push(OsString::from("--"));
    args.push(pathspec(path));
    let output = run(root, args)?;
    for record in records(&output.stdout) {
        let Some((head, name)) = split_record(record) else {
            continue;
        };
        // The pathspec also matches everything below a directory, and a
        // conflicted path is listed once per stage.
        if name != path.as_bytes() {
            continue;
        }
        let mut fields = head.split(|byte| *byte == b' ');
        // A gitlink names a commit that lives in another repository.
        if fields.next() == Some(b"160000") {
            return Ok(None);
        }
        let oid = lossy(fields.next().unwrap_or_default());
        if !is_full_oid(&oid) {
            return Err(GitFailure::new(
                "git ls-files -z -s -- <path>",
                format!("Expected a full 40 or 64 digit object id, got {oid:?}"),
            ));
        }
        return Ok(Some(blob_size(root, &oid)?));
    }
    Ok(None)
}

/// Size of the blob `oid` names, which only complete object ids can make Git
/// read.
pub(super) fn blob_size(root: &Path, oid: &str) -> Result<u64, GitFailure> {
    let output = run(root, ["cat-file", "-s", oid])?;
    let size = lossy(strip_newline(&output.stdout));
    size.parse::<u64>().map_err(|_| {
        GitFailure::new(
            "git cat-file -s <object>",
            format!("Git returned something other than a size, got {size:?}"),
        )
    })
}

/// Size of `path` in the tree `revision` names, `None` when the tree lacks it.
fn tree_size(root: &Path, revision: &OsStr, path: &GitPath) -> Result<Option<u64>, GitFailure> {
    let mut args = vec![
        OsString::from("ls-tree"),
        OsString::from("-z"),
        OsString::from("-l"),
        revision.to_os_string(),
    ];
    args.push(OsString::from("--"));
    args.push(pathspec(path));
    let output = run(root, args)?;
    for record in records(&output.stdout) {
        let Some((head, name)) = split_record(record) else {
            continue;
        };
        if name != path.as_bytes() {
            continue;
        }
        let fields: Vec<&[u8]> = head
            .split(|byte| *byte == b' ')
            .filter(|field| !field.is_empty())
            .collect();
        let [_mode, kind, _oid, size] = fields.as_slice() else {
            continue;
        };
        // `-` is what Git prints for a directory and for a submodule.
        if *size == b"-" || *kind == b"commit" {
            return Ok(None);
        }
        let size = lossy(size);
        return size.parse::<u64>().map(Some).map_err(|_| {
            GitFailure::new(
                "git ls-tree -z -l <revision> -- <path>",
                format!("Git returned something other than a size, got {size:?}"),
            )
        });
    }
    Ok(None)
}

/// The NUL-separated records of a `-z` listing.
pub(super) fn records(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
}

/// Splits one record of a `-z` listing into its fields and the raw path Git
/// prints after a tab.
pub(super) fn split_record(record: &[u8]) -> Option<(&[u8], &[u8])> {
    let tab = record.iter().position(|byte| *byte == b'\t')?;
    Some((&record[..tab], &record[tab + 1..]))
}

/// One diff as Git printed it, cut at the byte limit.
struct DiffOutput {
    bytes: Vec<u8>,
    /// Git had more to print than the limit allowed.
    exceeded: bool,
}

impl DiffOutput {
    /// Whether the header reports the path as added on the target side, which
    /// is what a rename looks like while its old name is out of the pathspec.
    fn is_added(&self) -> bool {
        self.header().any(|line| line.starts_with(b"new file mode"))
    }

    /// Whether Git said the file is binary instead of printing hunks.
    fn is_binary(&self) -> bool {
        self.lines()
            .any(|line| line.starts_with(b"Binary files ") || line.starts_with(b"GIT binary patch"))
    }

    /// The patch as text; one that was cut ends on a line boundary, because Git
    /// was stopped anywhere.
    fn text(self) -> String {
        let mut bytes = self.bytes;
        if self.exceeded {
            let end = bytes
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map_or(0, |index| index + 1);
            bytes.truncate(end);
        }
        lossy(&bytes)
    }

    /// Every line of the diff, as Git printed it.
    fn lines(&self) -> impl Iterator<Item = &[u8]> {
        self.bytes.split(|byte| *byte == b'\n')
    }

    /// The lines before the first hunk, which describe the file itself.
    fn header(&self) -> impl Iterator<Item = &[u8]> {
        self.lines().take_while(|line| !line.starts_with(b"@@"))
    }
}

/// Runs one `git diff`, keeping at most `limit` bytes of it.
///
/// Reading stops as soon as one byte more than `limit` has arrived and Git is
/// killed, so a diff of any size costs neither the memory nor the time it would
/// take to print it; the child is always reaped before this returns.
fn read_diff(root: &Path, args: &[OsString], limit: usize) -> Result<DiffOutput, GitFailure> {
    let shown = display_command(args);
    let mut command = git_command(root, args);
    command.stdin(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    // stderr is drained while stdout is read, so Git never blocks on a full
    // pipe; it is only ever reported as a failure reason.
    let stderr_task = thread::spawn(move || read_capped(&mut stderr, MAX_STDERR_BYTES));
    let read = read_up_to(&mut stdout, limit);
    // A failed read ends the call the way the limit does: Git is stopped, and
    // its exit status is no longer what this call reports. A process that
    // already ended cannot be killed, and is waited for either way.
    if !matches!(&read, Ok((_, false))) {
        super::stop_git(&mut child);
    }
    let status = child
        .wait()
        .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    let stderr = stderr_task
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("reading Git stderr failed")))
        .map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?
        .0;
    let (bytes, exceeded) =
        read.map_err(|error| GitFailure::new(shown.clone(), error.to_string()))?;
    if !exceeded && status.code() != Some(0) {
        return Err(GitFailure::new(
            shown,
            String::from_utf8_lossy(&stderr).trim().to_string(),
        ));
    }
    Ok(DiffOutput { bytes, exceeded })
}

/// Reads until EOF or until `limit + 1` bytes have arrived, and reports whether
/// there was more; nothing beyond that first extra byte is read.
pub(super) fn read_up_to<R: Read>(reader: &mut R, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    while bytes.len() <= limit {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok((bytes, false));
        }
        let kept = read.min(limit + 1 - bytes.len());
        bytes.extend_from_slice(&buffer[..kept]);
    }
    Ok((bytes, true))
}
