//! Line-level staging, unstaging and discarding of one file: [`apply`] applies
//! the lines a user selected in the patch of a single path, and
//! [`partial_patch`] is the pure half of it — the patch that changes exactly
//! those lines and nothing else.
//!
//! A patch is rebuilt from raw bytes and never from decoded text. The view
//! parsed a lossy rendering ([`PatchText::text`] replaces bytes that are not
//! UTF-8), but that rendering never removes or moves a `\n`, so cutting the same
//! text at `\n` finds exactly the lines the view numbered, and every other byte
//! is carried over the way Git printed it. Content in any encoding, and content
//! with CRLF line endings, is therefore staged, unstaged and discarded byte for
//! byte, where a patch decoded and re-encoded would quietly rewrite the file it
//! touched.
//!
//! The lines of a selection are numbered the way
//! `pitui_core::diff::parse_file_patch` numbers them: within a hunk, a line is
//! one of its body lines with the `\ No newline at end of file` markers left
//! out. A marker is not a line of the file at all — it says how the last line of
//! one side ends — so it travels with the line before it, and every hunk that is
//! written back is checked against Git's own rules for those markers first. A
//! selection can otherwise ask for a hunk that describes no file Git could
//! write: an unselected last line turned into context with a selected line
//! behind it. Such a hunk is refused and nothing is applied; the whole hunk is
//! what the user has to select instead.
//!
//! Two orientations, and one way of applying them. A selection is made on the
//! patch P = X → Y the view showed: `HEAD` → index for
//! [`SelectionSide::Unstage`], with the empty tree standing in for `HEAD` while
//! the branch has no commit yet, and index → working tree for
//! [`SelectionSide::Stage`] and [`SelectionSide::Discard`]. Staging asks for X
//! plus the selected additions minus the selected deletions, which is P with the
//! unselected additions gone and the unselected deletions turned into context.
//! Unstaging and discarding ask for Y without exactly the chosen changes, which
//! is not a patch of X at all: it is P read from its new side, where the
//! selected additions are deletions, the selected deletions are additions, the
//! unselected additions are context and the unselected deletions are on no side.
//! Both patches are applied forward.
//!
//! Applying the staging patch with `-R` instead — which is what this module once
//! did — is wrong three ways, and Git refuses two of them. An addition that is
//! not selected is dropped from the staging patch, so where it sat in Y is lost
//! and the reverse patch names positions the file does not have. A patch that
//! creates a file says so in its header, and Git takes the reverse of that
//! header only as the deletion of the whole file: with lines left it refuses,
//! and [`patch::untracked_patch`] synthesizes exactly that header for every
//! untracked file. And a patch that deletes a file has no preimage to apply
//! anything to, because the index holds nothing of a file whose deletion it
//! shows. A file P creates is therefore unstaged as a modification of the file
//! the index holds — or as its deletion, once every line of it is unstaged — and
//! a file P deletes is unstaged as a patch that creates it anew out of the
//! selected lines, in one hunk.
//!
//! Nothing reaches Git that the user was not shown. [`apply`] reads the patch
//! again with the context the view asked for and compares
//! [`PatchText::fingerprint`] with the value the view handed back: a file that
//! changed in between would stage lines the user never saw, so a mismatch is
//! [`SelectionError::Stale`] at a point where nothing has run that writes.
//! `git apply --check` then answers whether the patch applies at all, touching
//! nothing, before the same command runs for real; a refusal carries Git's own
//! stderr as [`SelectionError::Refused`].
//!
//! `--whitespace=nowarn` is passed always and outranks the repository's
//! `apply.whitespace`: `fix` would strip the trailing whitespace the user is
//! looking at and stage content the patch never named. A patch asked for without
//! context is applied with `--unidiff-zero`, the one way Git accepts a hunk that
//! has no context line to match. A discard is the one operation nothing can be
//! recovered from — the lines are gone from the working tree and the index never
//! held them — so the patch it applies is saved into the backup directory first,
//! and a backup that cannot be written applies nothing; `git apply -R` on that
//! file is what brings the lines back.

use std::{
    ffi::OsString,
    fmt, fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use pitui_core::GitPath;

use crate::GitFailure;

use super::{
    DiffEnd, full_oid, lossy, optional,
    patch::{PatchContext, PatchOptions, PatchText, patch, untracked},
    run_git,
    writes::check_paths,
};

/// The header lines a partial patch keeps as they were printed.
const HEADER_LINES: [&[u8]; 6] = [
    b"diff --git ",
    b"index ",
    b"new file mode ",
    b"deleted file mode ",
    b"--- ",
    b"+++ ",
];

/// The header lines of a rename, a copy or a rewrite. The old name of those is
/// the other half of the change, so no line of the new file can stand for it.
const RENAMED_LINES: [&[u8]; 6] = [
    b"rename from ",
    b"rename to ",
    b"copy from ",
    b"copy to ",
    b"similarity index ",
    b"dissimilarity index ",
];

/// The mode of a symlink, whose blob is the path it names and not its content.
const SYMLINK_MODE: &[u8] = b"120000";
/// The mode of a gitlink, which names a commit of another repository.
const GITLINK_MODE: &[u8] = b"160000";

/// What a byte that is not UTF-8 became in `PatchText::text`.
const NOT_UTF8_REPLACEMENT: char = '\u{FFFD}';

const BINARY: &str = "The file is binary, so its changes can only be applied as a whole.";
const NOT_UTF8: &str = "The file holds bytes that are not UTF-8, which a patch shows replaced, so its changes can \
     only be applied as a whole.";
const RENAMED: &str =
    "The file was renamed, copied or rewritten, so its changes can only be applied as a whole.";
const MODE_CHANGED: &str =
    "The mode of the file changed, so its changes can only be applied as a whole.";
const SYMLINK: &str = "The path is a symlink, so its changes can only be applied as a whole.";
const GITLINK: &str = "The path is a submodule, so its changes can only be applied as a whole.";
const LINE_ENDING_CHANGES: &str =
    "The last line of the file changes its line ending here; stage the whole hunk instead.";
const MARKER_WITHOUT_LINE: &str =
    "The patch says a line ends without a newline where no line can carry it.";
const HUNK_BEFORE_FILE: &str = "The selection would start a hunk before the first line of the file";

/// Which comparison the selection was made on, and therefore what applying it
/// does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionSide {
    /// index → worktree patch; the chosen lines are added to the index, from a
    /// patch built the same way round and applied with `git apply --cached`.
    Stage,
    /// HEAD → index patch; the chosen lines are taken back out of the index by a
    /// patch built index → index, applied with `git apply --cached`.
    Unstage,
    /// index → worktree patch; the chosen lines of the working tree go back to
    /// the index content by a patch built worktree → worktree, applied with
    /// `git apply` on the working tree alone.
    Discard,
}

/// The lines selected in one hunk of the patch, as the view numbered them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HunkSelection {
    /// The hunk, counting from `0` in the order the patch prints its hunks.
    pub hunk: usize,
    /// The lines of that hunk, counting from `0` over its body lines with the
    /// `\ No newline at end of file` markers left out. Any order is fine, and a
    /// line named twice is selected once.
    pub lines: Vec<usize>,
}

/// The lines of one file's patch a user selected.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LineSelection {
    /// One entry per hunk something was selected in, in hunk order.
    pub hunks: Vec<HunkSelection>,
}

/// What the client asks for: the lines it showed, and the patch it showed them
/// on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionRequest {
    pub side: SelectionSide,
    pub path: GitPath,
    pub selection: LineSelection,
    /// The context the view asked Git for, so the patch is regenerated exactly
    /// as it was shown.
    pub context: PatchContext,
    /// `PatchText::fingerprint()` of the patch the selection was made on.
    pub fingerprint: u64,
}

/// Why a selection was not applied.
///
/// Every variant but [`SelectionError::Git`] and [`SelectionError::Refused`] is
/// a refusal that came before anything was written.
#[derive(Debug)]
pub enum SelectionError {
    /// The selection names no line.
    Empty,
    /// The patch on disk is no longer the one the selection was made on
    /// (fingerprint mismatch).
    Stale,
    /// The regenerated patch exceeded the byte limit.
    Truncated,
    /// Partial operations are off for this file: binary, rename/copy, mode
    /// change, symlink, gitlink… carries the reason as a sentence.
    WholeFileOnly(String),
    /// The chosen lines cannot be applied on their own (see the marker rules);
    /// carries the reason.
    NotMappable(String),
    /// `git apply --check` refused the patch: its stderr.
    Refused(String),
    /// The backup of a discard could not be written; nothing was applied.
    Backup(String),
    Git(GitFailure),
}

impl fmt::Display for SelectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => {
                write!(formatter, "No line was selected; no Git command was run")
            }
            Self::Stale => write!(
                formatter,
                "The file changed since its patch was read; nothing was applied"
            ),
            Self::Truncated => write!(
                formatter,
                "The patch of this file is larger than this client reads, so no line can be \
                 selected; nothing was applied"
            ),
            Self::WholeFileOnly(reason) => write!(formatter, "{reason}"),
            Self::NotMappable(reason) => write!(formatter, "{reason}"),
            Self::Refused(stderr) => write!(formatter, "git apply refused the patch: {stderr}"),
            Self::Backup(reason) => write!(
                formatter,
                "The discarded lines could not be saved, so nothing was applied: {reason}"
            ),
            Self::Git(failure) => write!(formatter, "{failure}"),
        }
    }
}

impl std::error::Error for SelectionError {}

impl From<GitFailure> for SelectionError {
    /// A Git that could not be run at all, or that refused a read, is reported
    /// as what it said.
    fn from(failure: GitFailure) -> Self {
        Self::Git(failure)
    }
}

/// What [`apply`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionReport {
    pub side: SelectionSide,
    pub path: GitPath,
    /// Change lines (`+`/`-`) that were applied.
    pub lines: usize,
    /// Hunks the applied patch contained.
    pub hunks: usize,
    /// A sentence for a notice, for example `Staged 3 lines of src/main.rs`.
    pub message: String,
    /// For [`SelectionSide::Discard`]: the file the applied patch was saved to,
    /// so the discarded lines can be restored with `git apply -R` on it.
    pub backup: Option<PathBuf>,
}

/// The patch that applies `selection` to `patch` the way `side` applies it: the
/// same header, then only the hunks something was selected in, each holding what
/// the selected lines make of the file.
///
/// `patch` is one file's unified diff exactly as [`super::patch::patch`] prints
/// it, or the one [`super::patch::untracked_patch`] synthesizes, and it is read
/// as bytes: a hunk of a file that is not UTF-8 or that ends its lines with
/// `\r\n` comes out with every byte it went in with. The counts of a hunk that is
/// kept are recomputed from what it now holds, and where it starts on the new
/// side follows from the hunks before it, so the patch describes the file the
/// selection makes of the one it is applied to.
///
/// For [`SelectionSide::Stage`] that is the patch the view showed with the
/// unselected deletions as context and the unselected additions gone. For the
/// other two sides it is the patch the view showed read from its new side: the
/// selected additions as deletions, the selected deletions as additions, the
/// unselected additions as context and the unselected deletions on no side. A
/// file the shown patch created then comes out as a modification of the file
/// that side holds, or as its deletion when nothing of it is left, and a file
/// the shown patch deleted as a patch that creates it anew out of the selected
/// lines.
///
/// Nothing is returned that Git would refuse: a body line no hunk can hold ends
/// the patch the way Git's own parser ends it, a selection that names a line
/// that is not a change is an error rather than a patch that says nothing, and a
/// file whose change is not made of lines — binary, renamed, a mode change, a
/// symlink — is whole-file only.
pub fn partial_patch(
    patch: &[u8],
    selection: &LineSelection,
    side: SelectionSide,
) -> Result<Vec<u8>, SelectionError> {
    build(patch, selection, side).map(|built| built.bytes)
}

/// Applies the lines of `request` to the worktree at `root` and reports what it
/// did.
///
/// The path is checked before anything runs ([`check_paths`]). The patch is then
/// read again exactly as the view asked for it — index against working tree for
/// [`SelectionSide::Stage`] and [`SelectionSide::Discard`], `HEAD` (or the empty
/// tree, before the first commit) against the index for
/// [`SelectionSide::Unstage`] — and refused when it was cut at the byte limit,
/// when Git calls the file binary, when it holds bytes that are not UTF-8 (which
/// the patch shows replaced), or when its fingerprint is not the one the view
/// handed back. [`partial_patch`] builds what Git will be given in the direction
/// it is applied in, a discard saves it, and `git apply --check` runs before
/// `git apply` does: Git answers first, with nothing at stake.
///
/// `backup_dir` is where a discard keeps the patch it applies, as
/// `<YYYYMMDD-HHMMSS>-<fingerprint>.patch`. `None` discards without a way back;
/// the other two sides never write one, because the index or the working tree
/// still holds what they take away.
pub fn apply(
    root: &Path,
    request: &SelectionRequest,
    backup_dir: Option<&Path>,
) -> Result<SelectionReport, SelectionError> {
    check_paths(std::slice::from_ref(&request.path))?;
    let text = regenerate(root, request)?;
    if text.truncated {
        return Err(SelectionError::Truncated);
    }
    if text.binary {
        return Err(SelectionError::WholeFileOnly(BINARY.to_string()));
    }
    // `PatchText` is text: a byte that is not UTF-8 came through replaced, and
    // applying that would write the replacement into the file.
    if text.text.contains(NOT_UTF8_REPLACEMENT) {
        return Err(SelectionError::WholeFileOnly(NOT_UTF8.to_string()));
    }
    if text.fingerprint() != request.fingerprint {
        return Err(SelectionError::Stale);
    }
    let built = build(text.text.as_bytes(), &request.selection, request.side)?;
    let backup = match backup_dir {
        Some(directory) if request.side == SelectionSide::Discard => {
            Some(save_backup(directory, &built.bytes)?)
        }
        _ => None,
    };
    run_apply(root, request.side, request.context, &built.bytes)?;
    Ok(report(request, &built, backup))
}

/// The partial patch and what it changes, which is what a report counts.
struct Built {
    bytes: Vec<u8>,
    /// Change lines the patch holds, which are the selected ones.
    lines: usize,
    /// Hunks the patch holds.
    hunks: usize,
}

/// The hunks of a patch that were written, and what they change.
struct Kept {
    bytes: Vec<u8>,
    hunks: usize,
    /// Change lines the hunks hold, which are the selected ones.
    lines: usize,
    /// The lines the hunks hold as context, which for a deleted file is whether
    /// anything of it is left.
    context: usize,
}

/// The patch of one file, split into the header and the hunks.
struct Split<'a> {
    /// The lines before the first hunk header, as printed.
    header: Vec<&'a [u8]>,
    hunks: Vec<Hunk<'a>>,
    /// What the header says the patch does to the file itself.
    kind: HeaderKind<'a>,
}

impl<'a> Split<'a> {
    /// Splits `patch` and refuses what cannot be rebuilt line by line: a file
    /// Git calls binary, a rename, a copy, a mode change, a symlink or a
    /// submodule, and a header line this client cannot read.
    fn parse(patch: &'a [u8]) -> Result<Self, SelectionError> {
        let lines = split_lines(patch);
        let first_hunk = lines
            .iter()
            .position(|line| line.starts_with(b"@@ "))
            .unwrap_or(lines.len());
        for line in &lines {
            // Binary content is announced where the hunks would be, and
            // everything after it is payload rather than lines.
            if line.starts_with(b"Binary files ") || line.starts_with(b"GIT binary patch") {
                return Err(SelectionError::WholeFileOnly(BINARY.to_string()));
            }
        }
        for line in &lines[..first_hunk] {
            refuse_header_line(line)?;
        }
        let header = &lines[..first_hunk];
        let kind = match mode_of(header, b"new file mode ") {
            Some(mode) => HeaderKind::NewFile(mode),
            None => match mode_of(header, b"deleted file mode ") {
                Some(mode) => HeaderKind::DeletedFile(mode),
                None => HeaderKind::Plain,
            },
        };
        let mut hunks: Vec<Hunk<'a>> = Vec::new();
        for line in &lines[first_hunk..] {
            let line: &[u8] = line;
            // An empty line is an empty context line, the way the view's parser
            // reads one.
            let Some(&byte) = line.first() else {
                add_line(&mut hunks, Kind::Context, line);
                continue;
            };
            match byte {
                b'@' if line.starts_with(b"@@ ") => hunks.push(Hunk::parse(line)?),
                b' ' => add_line(&mut hunks, Kind::Context, &line[1..]),
                b'-' => add_line(&mut hunks, Kind::Deletion, &line[1..]),
                b'+' => add_line(&mut hunks, Kind::Addition, &line[1..]),
                b'\\' => attach_marker(&mut hunks, line)?,
                // Anything else is no line of this file's patch, and Git's own
                // parser stops here too.
                _ => break,
            }
        }
        Ok(Self {
            header: header.to_vec(),
            hunks,
            kind,
        })
    }
}

/// What the header of a patch says about the file it changes, which is what a
/// patch built the other way round has to say differently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeaderKind<'a> {
    /// A file that exists on both sides of the patch.
    Plain,
    /// A file the patch creates, with the mode it gives it.
    NewFile(&'a [u8]),
    /// A file the patch deletes, with the mode it had.
    DeletedFile(&'a [u8]),
}

/// One hunk of the patch as it was printed.
struct Hunk<'a> {
    /// Where the hunk starts on the old side, as printed.
    old_start: usize,
    /// How many lines it holds on the old side, as printed; a count the header
    /// leaves out is one.
    old_count: usize,
    /// Where the hunk starts on the new side, as printed: the side a patch built
    /// the other way round starts from. How many lines it holds there is read
    /// again from the body, so it is not kept.
    new_start: usize,
    /// Everything after the second `@@` of the header, kept as it is.
    section: &'a [u8],
    body: Vec<Line<'a>>,
}

impl<'a> Hunk<'a> {
    /// Reads a `@@ -a[,b] +c[,d] @@ …` header line; a header that does not read
    /// is refused rather than guessed at.
    fn parse(line: &'a [u8]) -> Result<Self, SelectionError> {
        let Some((old_start, old_count, new_start, _new_count, section)) = hunk_header(line) else {
            return Err(SelectionError::NotMappable(format!(
                "The patch holds a hunk header this client cannot read: {}",
                lossy(line)
            )));
        };
        Ok(Self {
            old_start,
            old_count,
            new_start,
            section,
            body: Vec::new(),
        })
    }
}

/// One body line of a hunk.
struct Line<'a> {
    kind: Kind,
    /// The bytes after the leading character.
    content: &'a [u8],
    /// The `\ No newline at end of file` line printed after this one, if any.
    marker: Option<&'a [u8]>,
}

/// What one body line does to the file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    /// On both sides.
    Context,
    /// On the old side alone.
    Deletion,
    /// On the new side alone.
    Addition,
}

impl Kind {
    /// The character Git prints a line of this kind behind.
    fn lead(self) -> u8 {
        match self {
            Self::Context => b' ',
            Self::Deletion => b'-',
            Self::Addition => b'+',
        }
    }
}

/// The ranges a recomputed hunk header names.
struct Ranges {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
}

/// Builds the partial patch of `patch` for `selection` the way `side` applies
/// it, and counts what it changes.
fn build(
    patch: &[u8],
    selection: &LineSelection,
    side: SelectionSide,
) -> Result<Built, SelectionError> {
    if selection.hunks.iter().all(|hunk| hunk.lines.is_empty()) {
        return Err(SelectionError::Empty);
    }
    let split = Split::parse(patch)?;
    let marks = marks(&split, selection)?;
    match side {
        // The index is the old side of the patch the view showed, so what is
        // staged is taken out of that patch as it was printed.
        SelectionSide::Stage => write_forward(&split, &marks),
        // The other two sides change the file the view showed the new side of,
        // so their patch starts from there and is applied forward.
        SelectionSide::Unstage | SelectionSide::Discard => write_reverse(&split, &marks),
    }
}

/// For every hunk of the patch, whether each of its body lines is selected.
/// Every hunk and every line has to be one the patch has, hunks in order and
/// each once, and a line has to be a change: context is on both sides, so
/// selecting it would say nothing.
fn marks(split: &Split<'_>, selection: &LineSelection) -> Result<Vec<Vec<bool>>, SelectionError> {
    let mut marks: Vec<Vec<bool>> = split
        .hunks
        .iter()
        .map(|hunk| vec![false; hunk.body.len()])
        .collect();
    let mut previous: Option<usize> = None;
    for entry in &selection.hunks {
        let Some(hunk) = marks.get_mut(entry.hunk) else {
            return Err(SelectionError::NotMappable(format!(
                "The selection names hunk {}, which a patch of {} hunks does not have",
                entry.hunk,
                marks.len()
            )));
        };
        match previous {
            Some(before) if before == entry.hunk => {
                return Err(SelectionError::NotMappable(format!(
                    "The selection names hunk {} twice",
                    entry.hunk
                )));
            }
            Some(before) if before > entry.hunk => {
                return Err(SelectionError::NotMappable(format!(
                    "The selection names hunk {} after hunk {}",
                    entry.hunk, before
                )));
            }
            _ => previous = Some(entry.hunk),
        }
        let body = &split.hunks[entry.hunk].body;
        for index in &entry.lines {
            let Some(line) = body.get(*index) else {
                return Err(SelectionError::NotMappable(format!(
                    "The selection names line {} of hunk {}, which a hunk of {} lines does not \
                     have",
                    index,
                    entry.hunk,
                    body.len()
                )));
            };
            if line.kind == Kind::Context {
                return Err(SelectionError::NotMappable(format!(
                    "The selection names line {} of hunk {}, which is a context line; only added \
                     and removed lines can be selected",
                    index, entry.hunk
                )));
            }
            // A line named twice is selected once, and the order the lines come
            // in is the order the user clicked them in.
            hunk[*index] = true;
        }
    }
    Ok(marks)
}

/// The patch that stages the selected lines: the patch the view showed with the
/// unselected parts taken out, applied to the file its old side names.
fn write_forward(split: &Split<'_>, marks: &[Vec<bool>]) -> Result<Built, SelectionError> {
    let kept = keep(split, marks, rebuild_forward, Ranges::forward)?;
    let mut bytes = Vec::new();
    write_header(&mut bytes, &split.header, kept.context)?;
    bytes.extend_from_slice(&kept.bytes);
    Ok(Built {
        bytes,
        lines: kept.lines,
        hunks: kept.hunks,
    })
}

/// The patch that unstages or discards the selected lines, built from the side
/// the patch the view showed ends on, so it applies forward where a reverse of
/// the staging patch would name positions the file does not have.
fn write_reverse(split: &Split<'_>, marks: &[Vec<bool>]) -> Result<Built, SelectionError> {
    match split.kind {
        // The index holds nothing of a file whose deletion it shows, so the
        // lines that come back are a file created anew.
        HeaderKind::DeletedFile(mode) => write_created(split, marks, mode),
        // A file the shown patch created whose every line is unstaged is gone,
        // and a deletion is the only patch Git takes for that.
        HeaderKind::NewFile(mode) if marks.iter().all(|hunk| hunk.iter().all(|&s| s)) => {
            write_removed(split, mode)
        }
        // Everything else is a modification of the file that side holds.
        _ => write_kept(split, marks),
    }
}

/// The reverse patch of a file that stays a file: the hunks that hold a selected
/// line, under the header the shown patch's kind turns into.
fn write_kept(split: &Split<'_>, marks: &[Vec<bool>]) -> Result<Built, SelectionError> {
    let kept = keep(split, marks, rebuild_reverse, Ranges::reverse)?;
    let mut bytes = Vec::new();
    write_reverse_header(&mut bytes, split)?;
    bytes.extend_from_slice(&kept.bytes);
    Ok(Built {
        bytes,
        lines: kept.lines,
        hunks: kept.hunks,
    })
}

/// The reverse patch of a file the shown patch created whose every line is
/// unstaged. Nothing of it is left, so the file is deleted, in one hunk that
/// holds every line of it; `mode` is the mode the shown patch gives the file.
fn write_removed(split: &Split<'_>, mode: &[u8]) -> Result<Built, SelectionError> {
    // Every line of the file is on the new side of the shown patch, in the order
    // it printed them, and a deletion has no context: all of them go.
    let mut body: Vec<Line<'_>> = Vec::new();
    for line in split.hunks.iter().flat_map(|hunk| &hunk.body) {
        match line.kind {
            Kind::Context | Kind::Addition => body.push(Line {
                kind: Kind::Deletion,
                content: line.content,
                marker: line.marker,
            }),
            // A line the shown patch removed was never in the file it created.
            Kind::Deletion => {}
        }
    }
    check_body(&body)?;
    let name = file_name(&split.header, "creates")?;
    let mut bytes = Vec::new();
    write_diff_line(&mut bytes, name);
    write_named(&mut bytes, b"deleted file mode ", mode);
    write_named(&mut bytes, b"--- a/", name);
    write_line(&mut bytes, b"+++ /dev/null");
    let lines = body.len();
    write_hunk(
        &mut bytes,
        &Ranges {
            old_start: 1,
            old_count: lines,
            new_start: 0,
            new_count: 0,
        },
        b"",
        &body,
    );
    Ok(Built {
        bytes,
        lines,
        hunks: 1,
    })
}

/// The reverse patch of a file the shown patch deleted. That side of it holds
/// nothing, so the lines that come back are the whole file: one hunk that adds
/// them, in their order, under a header that creates the file with the mode the
/// shown patch says it had.
fn write_created(
    split: &Split<'_>,
    marks: &[Vec<bool>],
    mode: &[u8],
) -> Result<Built, SelectionError> {
    // What were several hunks of a removal are one hunk here, because a file
    // created anew has no lines around the added ones to be context to.
    let mut body: Vec<Line<'_>> = Vec::new();
    for (hunk, selected) in split.hunks.iter().zip(marks) {
        for (line, selected) in hunk.body.iter().zip(selected) {
            if *selected {
                body.push(Line {
                    kind: Kind::Addition,
                    content: line.content,
                    marker: line.marker,
                });
            }
        }
    }
    check_body(&body)?;
    let name = file_name(&split.header, "deletes")?;
    let mut bytes = Vec::new();
    write_diff_line(&mut bytes, name);
    write_named(&mut bytes, b"new file mode ", mode);
    write_line(&mut bytes, b"--- /dev/null");
    write_named(&mut bytes, b"+++ b/", name);
    let lines = body.len();
    write_hunk(
        &mut bytes,
        &Ranges {
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: lines,
        },
        b"",
        &body,
    );
    Ok(Built {
        bytes,
        lines,
        hunks: 1,
    })
}

/// Rebuilds every hunk of the patch with `rebuild` and writes the ones that
/// change something, at the ranges `place` computes for them. A hunk nothing was
/// selected in is no change at all, so it is not printed: a hunk of context
/// alone says nothing.
fn keep<'a>(
    split: &Split<'a>,
    marks: &[Vec<bool>],
    rebuild: fn(&Hunk<'a>, &[bool]) -> Vec<Line<'a>>,
    place: fn(&Hunk<'_>, &[Line<'_>], i64) -> Result<Ranges, SelectionError>,
) -> Result<Kept, SelectionError> {
    let mut bytes = Vec::new();
    let mut kept = 0;
    let mut lines = 0;
    let mut context = 0;
    // How far the hunks written before moved the new side.
    let mut cumdelta: i64 = 0;
    for (hunk, selected) in split.hunks.iter().zip(marks) {
        let body = rebuild(hunk, selected);
        let deletions = count(&body, Kind::Deletion);
        let additions = count(&body, Kind::Addition);
        if deletions + additions == 0 {
            continue;
        }
        check_body(&body)?;
        let ranges = place(hunk, &body, cumdelta)?;
        write_hunk(&mut bytes, &ranges, hunk.section, &body);
        cumdelta += additions as i64 - deletions as i64;
        kept += 1;
        lines += deletions + additions;
        context += count(&body, Kind::Context);
    }
    Ok(Kept {
        bytes,
        hunks: kept,
        lines,
        context,
    })
}

/// The body of one hunk of the patch that stages the selected lines: the context
/// as it was, the selected deletions as deletions, the unselected ones as the
/// context they now are (they are on both sides of the smaller change), the
/// selected additions as additions and the unselected ones gone.
fn rebuild_forward<'a>(hunk: &Hunk<'a>, selected: &[bool]) -> Vec<Line<'a>> {
    hunk.body
        .iter()
        .zip(selected)
        .filter_map(|(line, selected)| {
            // An added line that is not selected is on no side of the smaller
            // change; everything else is still on at least one.
            if line.kind == Kind::Addition && !*selected {
                return None;
            }
            Some(Line {
                // A removed line that is not selected is on both sides now, and
                // a marker behind it then says the same about the new side.
                kind: match line.kind {
                    Kind::Deletion if !*selected => Kind::Context,
                    kind => kind,
                },
                content: line.content,
                marker: line.marker,
            })
        })
        .collect()
}

/// The body of one hunk of the patch that unstages or discards the selected
/// lines, which is the body the view showed read from its new side: the file
/// there keeps every line it has, come what may, minus the additions that were
/// selected and plus the deletions that were.
///
/// The lines keep the order the shown hunk printed them in, so a removal and the
/// addition that replaced it come out as `+` before `-`. Git reads the two sides
/// of a hunk off the character a line starts with and not off that order, so the
/// patch says the same change either way.
fn rebuild_reverse<'a>(hunk: &Hunk<'a>, selected: &[bool]) -> Vec<Line<'a>> {
    hunk.body
        .iter()
        .zip(selected)
        .filter_map(|(line, selected)| {
            let kind = match line.kind {
                // On both sides whatever is selected: the line stays where it is.
                Kind::Context => Kind::Context,
                // An addition stays in the file unless it is the one taken out.
                Kind::Addition if *selected => Kind::Deletion,
                Kind::Addition => Kind::Context,
                // A removal is either made back or stays made, and a removal
                // that stays made is on no side of this change at all.
                Kind::Deletion if *selected => Kind::Addition,
                Kind::Deletion => return None,
            };
            Some(Line {
                kind,
                content: line.content,
                marker: line.marker,
            })
        })
        .collect()
}

/// Checks a hunk that was rebuilt against the rules Git's own parser applies to
/// `\ No newline at end of file`: a marker belongs to the line before it, and it
/// ends the file on the side that line is on. Behind an added or a context line
/// both sides end there, so nothing may follow it; behind a removed line only the
/// old file ends, so the lines that replace it may follow, and the last of those
/// may carry a marker of its own.
fn check_body(body: &[Line<'_>]) -> Result<(), SelectionError> {
    for (index, line) in body.iter().enumerate() {
        if line.marker.is_none() {
            continue;
        }
        match line.kind {
            Kind::Context | Kind::Addition => {
                if index + 1 != body.len() {
                    return Err(SelectionError::NotMappable(LINE_ENDING_CHANGES.to_string()));
                }
            }
            Kind::Deletion => {
                if body[index + 1..]
                    .iter()
                    .any(|later| later.kind != Kind::Addition)
                {
                    return Err(SelectionError::NotMappable(LINE_ENDING_CHANGES.to_string()));
                }
            }
        }
    }
    Ok(())
}

impl Ranges {
    /// The ranges of a hunk rebuilt the way the shown patch goes, from what it
    /// holds now. The old side keeps its position, because the hunk still starts
    /// where it did, and the new side starts where the hunks before this one put
    /// it. A hunk that held nothing on the old side — the `@@ -0,0 +1 @@` of a
    /// new file, or the `@@ -2,0 +3 @@` of a patch without context — names the
    /// line its lines go after, one further on.
    fn forward(hunk: &Hunk<'_>, body: &[Line<'_>], cumdelta: i64) -> Result<Self, SelectionError> {
        let context = count(body, Kind::Context);
        let new_start = hunk.old_start as i64 + i64::from(hunk.old_count == 0) + cumdelta;
        if new_start < 0 {
            return Err(SelectionError::NotMappable(HUNK_BEFORE_FILE.to_string()));
        }
        Ok(Self {
            old_start: hunk.old_start,
            old_count: context + count(body, Kind::Deletion),
            new_start: new_start as usize,
            new_count: context + count(body, Kind::Addition),
        })
    }

    /// The ranges of a hunk rebuilt the other way round, so that its old side is
    /// the new side of the hunk the view showed: the file there is the one the
    /// patch is applied to, and the hunk starts in it exactly where the shown
    /// hunk ended. A hunk that holds nothing there — a change the shown patch
    /// only removed — names the line its lines go after, one further on, which is
    /// where the new side starts too.
    fn reverse(hunk: &Hunk<'_>, body: &[Line<'_>], cumdelta: i64) -> Result<Self, SelectionError> {
        let context = count(body, Kind::Context);
        let old_count = context + count(body, Kind::Deletion);
        let new_start = hunk.new_start as i64 + i64::from(old_count == 0) + cumdelta;
        if new_start < 0 {
            return Err(SelectionError::NotMappable(HUNK_BEFORE_FILE.to_string()));
        }
        Ok(Self {
            old_start: hunk.new_start,
            old_count,
            new_start: new_start as usize,
            new_count: context + count(body, Kind::Addition),
        })
    }
}

/// Writes the header of the patch as it was printed, with one exception: a
/// deleted file whose selected lines do not remove it all. `deleted file mode`
/// and `+++ /dev/null` say the file is gone, and Git refuses a patch that says so
/// and still holds content (`deleted file <path> still has contents`), so the two
/// lines become the modification the selection made of them.
fn write_header(
    out: &mut Vec<u8>,
    header: &[&[u8]],
    remaining: usize,
) -> Result<(), SelectionError> {
    let deleted = remaining > 0
        && header
            .iter()
            .any(|line| line.starts_with(b"deleted file mode "));
    for line in header {
        if deleted && line.starts_with(b"deleted file mode ") {
            continue;
        }
        if deleted && line.starts_with(b"+++ /dev/null") {
            // The old name is the file's own; a deletion prints it once.
            let name = file_name(header, "deletes")?;
            write_named(out, b"+++ b/", name);
            continue;
        }
        write_line(out, line);
    }
    Ok(())
}

/// Writes the header of a patch built the other way round from the one the view
/// showed. A file that patch created is a file this one modifies, so the
/// `new file mode` line and the `index` line — which names a blob nothing holds
/// any more — go, and the `---` line names the file instead of `/dev/null`.
/// Everything else is the header as it was printed, because the names, the modes
/// and the section text say the same both ways.
fn write_reverse_header(out: &mut Vec<u8>, split: &Split<'_>) -> Result<(), SelectionError> {
    let created = matches!(split.kind, HeaderKind::NewFile(_));
    for line in &split.header {
        if created && (line.starts_with(b"new file mode ") || line.starts_with(b"index ")) {
            continue;
        }
        if created && line.starts_with(b"--- /dev/null") {
            let name = file_name(&split.header, "creates")?;
            write_named(out, b"--- a/", name);
            continue;
        }
        write_line(out, line);
    }
    Ok(())
}

/// `diff --git a/<name> b/<name>`: the first line of every patch, which names
/// the file on both of its sides.
fn write_diff_line(out: &mut Vec<u8>, name: &[u8]) {
    out.extend_from_slice(b"diff --git a/");
    out.extend_from_slice(name);
    out.extend_from_slice(b" b/");
    out.extend_from_slice(name);
    out.push(b'\n');
}

/// A header line made of `head` and the name or the mode it names.
fn write_named(out: &mut Vec<u8>, head: &[u8], named: &[u8]) {
    out.extend_from_slice(head);
    out.extend_from_slice(named);
    out.push(b'\n');
}

/// One header line as it was printed, or a fixed one, and the newline that ends
/// it.
fn write_line(out: &mut Vec<u8>, line: &[u8]) {
    out.extend_from_slice(line);
    out.push(b'\n');
}

/// Writes one hunk: its recomputed header, then its body lines, each with the
/// marker line printed behind it.
fn write_hunk(out: &mut Vec<u8>, ranges: &Ranges, section: &[u8], body: &[Line<'_>]) {
    out.extend_from_slice(b"@@ -");
    write_range(out, ranges.old_start, ranges.old_count);
    out.extend_from_slice(b" +");
    write_range(out, ranges.new_start, ranges.new_count);
    out.extend_from_slice(b" @@");
    out.extend_from_slice(section);
    out.push(b'\n');
    for line in body {
        out.push(line.kind.lead());
        out.extend_from_slice(line.content);
        out.push(b'\n');
        if let Some(marker) = line.marker {
            out.extend_from_slice(marker);
            out.push(b'\n');
        }
    }
}

/// `start` and `count` the way Git prints them, with a count of one left out.
fn write_range(out: &mut Vec<u8>, start: usize, count: usize) {
    out.extend_from_slice(start.to_string().as_bytes());
    if count != 1 {
        out.push(b',');
        out.extend_from_slice(count.to_string().as_bytes());
    }
}

fn count(body: &[Line<'_>], kind: Kind) -> usize {
    body.iter().filter(|line| line.kind == kind).count()
}

/// Appends a body line to the hunk being read. Everything before the first hunk
/// header is a header line, so there always is one.
fn add_line<'a>(hunks: &mut Vec<Hunk<'a>>, kind: Kind, content: &'a [u8]) {
    if let Some(hunk) = hunks.last_mut() {
        hunk.body.push(Line {
            kind,
            content,
            marker: None,
        });
    }
}

/// Attaches a `\ No newline at end of file` line to the body line before it,
/// which is the line it says something about.
fn attach_marker<'a>(hunks: &mut Vec<Hunk<'a>>, marker: &'a [u8]) -> Result<(), SelectionError> {
    let Some(line) = hunks.last_mut().and_then(|hunk| hunk.body.last_mut()) else {
        return Err(SelectionError::NotMappable(MARKER_WITHOUT_LINE.to_string()));
    };
    if line.marker.replace(marker).is_some() {
        return Err(SelectionError::NotMappable(MARKER_WITHOUT_LINE.to_string()));
    }
    Ok(())
}

/// Reads `@@ -a[,b] +c[,d] @@ …`: where the hunk starts and how long it is on
/// each side, and the section text after the second `@@`.
fn hunk_header(line: &[u8]) -> Option<(usize, usize, usize, usize, &[u8])> {
    let rest = line.strip_prefix(b"@@ ")?;
    let (old, rest) = range(rest, b'-')?;
    let (new, rest) = range(skip_spaces(rest), b'+')?;
    let section = skip_spaces(rest).strip_prefix(b"@@")?;
    Some((old.0, old.1, new.0, new.1, section))
}

/// Reads `marker`, a number and an optional `,count`, which is one when it is
/// left out.
fn range(bytes: &[u8], marker: u8) -> Option<((usize, usize), &[u8])> {
    let rest = bytes.strip_prefix(&[marker])?;
    let end = digits_end(rest);
    let start = digits(&rest[..end])?;
    let rest = &rest[end..];
    let Some(counted) = rest.strip_prefix(b",") else {
        return Some(((start, 1), rest));
    };
    let end = digits_end(counted);
    Some(((start, digits(&counted[..end])?), &counted[end..]))
}

/// Where the digits at the start of `bytes` end.
fn digits_end(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(bytes.len())
}

fn digits(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn skip_spaces(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|byte| *byte != b' ')
        .unwrap_or(bytes.len());
    &bytes[end..]
}

/// The mode a header line of `prefix` names, where the header has one.
fn mode_of<'a>(header: &[&'a [u8]], prefix: &[u8]) -> Option<&'a [u8]> {
    header
        .iter()
        .find_map(|line| line.strip_prefix(prefix))
        .filter(|mode| !mode.is_empty())
}

/// The name of the file a header changes, from the `--- a/…` or `+++ b/…` line
/// that names it rather than `/dev/null`. `changes` says what the patch does to
/// the file, for a header that names none: the two lines a patch prints for a
/// file it creates or deletes are written from its name, so it has to have one.
fn file_name<'a>(header: &[&'a [u8]], changes: &str) -> Result<&'a [u8], SelectionError> {
    header
        .iter()
        .find_map(|line| {
            line.strip_prefix(b"--- a/")
                .or_else(|| line.strip_prefix(b"+++ b/"))
                .filter(|name| !name.is_empty())
        })
        .ok_or_else(|| {
            SelectionError::NotMappable(format!(
                "The patch {changes} a file whose name this client cannot read"
            ))
        })
}

/// Refuses a header line that names a change no line of the file can stand for,
/// and one this client cannot read.
fn refuse_header_line(line: &[u8]) -> Result<(), SelectionError> {
    if RENAMED_LINES.iter().any(|prefix| line.starts_with(prefix)) {
        return Err(SelectionError::WholeFileOnly(RENAMED.to_string()));
    }
    if line.starts_with(b"old mode ") || line.starts_with(b"new mode ") {
        return Err(SelectionError::WholeFileOnly(MODE_CHANGED.to_string()));
    }
    if let Some(mode) = line
        .strip_prefix(b"new file mode ")
        .or_else(|| line.strip_prefix(b"deleted file mode "))
    {
        if mode.starts_with(SYMLINK_MODE) {
            return Err(SelectionError::WholeFileOnly(SYMLINK.to_string()));
        }
        if mode.starts_with(GITLINK_MODE) {
            return Err(SelectionError::WholeFileOnly(GITLINK.to_string()));
        }
    }
    if HEADER_LINES.iter().any(|prefix| line.starts_with(prefix)) {
        return Ok(());
    }
    Err(SelectionError::NotMappable(format!(
        "The patch holds a header line this client cannot read: {}",
        lossy(line)
    )))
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

/// The patch the selection was made on, read again exactly as the view asked for
/// it.
fn regenerate(root: &Path, request: &SelectionRequest) -> Result<PatchText, SelectionError> {
    let options = PatchOptions {
        context: request.context,
        ignore_space: false,
    };
    match request.side {
        SelectionSide::Stage | SelectionSide::Discard => {
            let text = patch(
                root,
                &DiffEnd::Index,
                &DiffEnd::Worktree,
                &request.path,
                &options,
            )?;
            // A path the index does not hold is in no diff of Git's at all, so
            // the same patch is read from the working tree instead.
            if text.text.is_empty() {
                return Ok(untracked(root, &request.path)?);
            }
            Ok(text)
        }
        SelectionSide::Unstage => {
            // Before the first commit there is no tree to take lines back to,
            // and the view shows the Staged section against the empty one, so
            // that is the patch the selection was made on.
            let base = match optional(root, ["rev-parse", "--verify", "--quiet", "HEAD"])? {
                Some(head) => {
                    DiffEnd::Commit(full_oid("git rev-parse --verify --quiet HEAD", &head)?)
                }
                None => DiffEnd::EmptyTree,
            };
            Ok(patch(
                root,
                &base,
                &DiffEnd::Index,
                &request.path,
                &options,
            )?)
        }
    }
}

/// Runs `git apply` on the patch, on stdin, forward: once with `--check`, which
/// touches nothing and answers whether Git takes it, and once for real. The
/// patch is built in the direction it is applied in, so no side needs `-R`.
fn run_apply(
    root: &Path,
    side: SelectionSide,
    context: PatchContext,
    bytes: &[u8],
) -> Result<(), SelectionError> {
    let mut args: Vec<OsString> = vec![
        OsString::from("apply"),
        // This outranks `apply.whitespace` of the repository, whose `fix` would
        // rewrite the very content being applied.
        OsString::from("--whitespace=nowarn"),
    ];
    if matches!(side, SelectionSide::Stage | SelectionSide::Unstage) {
        args.push(OsString::from("--cached"));
    }
    if context == PatchContext::Lines(0) {
        args.push(OsString::from("--unidiff-zero"));
    }
    let mut check = args.clone();
    check.push(OsString::from("--check"));
    check.push(OsString::from("-"));
    run_git(root, check, &[0], bytes).map_err(|failure| SelectionError::Refused(failure.stderr))?;
    args.push(OsString::from("-"));
    run_git(root, args, &[0], bytes).map_err(|failure| SelectionError::Refused(failure.stderr))?;
    Ok(())
}

/// Writes the patch a discard is about to apply into `directory`, so the lines it
/// removes can be brought back with `git apply -R` on that file.
fn save_backup(directory: &Path, bytes: &[u8]) -> Result<PathBuf, SelectionError> {
    let path = directory.join(format!(
        "{}-{:016x}.patch",
        timestamp(),
        super::patch::fingerprint(bytes)
    ));
    fs::create_dir_all(directory).map_err(|error| SelectionError::Backup(error.to_string()))?;
    fs::write(&path, bytes).map_err(|error| SelectionError::Backup(error.to_string()))?;
    Ok(path)
}

/// `YYYYMMDD-HHMMSS` of now, in UTC, for the name of a backup file.
fn timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |passed| passed.as_secs());
    format_time(civil(seconds))
}

/// The UTC date and time of a moment in seconds since the epoch.
fn civil(seconds: u64) -> (i64, i64, i64, u32, u32, u32) {
    const SECONDS_PER_DAY: u64 = 24 * 60 * 60;
    let days = i64::try_from(seconds / SECONDS_PER_DAY).unwrap_or(i64::MAX);
    let rest = seconds % SECONDS_PER_DAY;
    // The day of a year, a month and a day of it, by the civil calendar; the
    // shift starts a year on the first of March, which leaves the leap day at
    // the end of it.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_of_year = (5 * day_of_year + 2) / 153;
    let day_of_month = day_of_year - (153 * month_of_year + 2) / 5 + 1;
    let month = if month_of_year < 10 {
        month_of_year + 3
    } else {
        month_of_year - 9
    };
    (
        year_of_era + era * 400 + i64::from(month <= 2),
        month,
        day_of_month,
        (rest / 3600) as u32,
        (rest % 3600 / 60) as u32,
        (rest % 60) as u32,
    )
}

/// A date and a time of day as `YYYYMMDD-HHMMSS`.
fn format_time((year, month, day, hour, minute, second): (i64, i64, i64, u32, u32, u32)) -> String {
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn report(request: &SelectionRequest, built: &Built, backup: Option<PathBuf>) -> SelectionReport {
    let verb = match request.side {
        SelectionSide::Stage => "Staged",
        SelectionSide::Unstage => "Unstaged",
        SelectionSide::Discard => "Discarded",
    };
    SelectionReport {
        side: request.side,
        path: request.path.clone(),
        lines: built.lines,
        hunks: built.hunks,
        message: format!(
            "{verb} {} {} of {}",
            built.lines,
            if built.lines == 1 { "line" } else { "lines" },
            request.path
        ),
        backup,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A selection of `lines` (counting from `0`) in each named hunk.
    fn selection(entries: &[(usize, &[usize])]) -> LineSelection {
        LineSelection {
            hunks: entries
                .iter()
                .map(|(hunk, lines)| HunkSelection {
                    hunk: *hunk,
                    lines: lines.to_vec(),
                })
                .collect(),
        }
    }

    /// [`partial_patch`] on text, as text; the bytes that are not text have their
    /// own test.
    fn on(side: SelectionSide, text: &str, entries: &[(usize, &[usize])]) -> String {
        String::from_utf8(partial_patch(text.as_bytes(), &selection(entries), side).unwrap())
            .unwrap()
    }

    /// The patch that stages `entries`, as text.
    fn staged(text: &str, entries: &[(usize, &[usize])]) -> String {
        on(SelectionSide::Stage, text, entries)
    }

    /// The patch that unstages or discards `entries`, as text.
    fn reversed(text: &str, entries: &[(usize, &[usize])]) -> String {
        on(SelectionSide::Unstage, text, entries)
    }

    fn refused(side: SelectionSide, text: &str, entries: &[(usize, &[usize])]) -> SelectionError {
        partial_patch(text.as_bytes(), &selection(entries), side).unwrap_err()
    }

    /// What [`build`] counts for a selection, which is what a report says.
    fn counted(side: SelectionSide, text: &str, entries: &[(usize, &[usize])]) -> (usize, usize) {
        let built = build(text.as_bytes(), &selection(entries), side).unwrap();
        (built.lines, built.hunks)
    }

    const THREE_HUNKS: &str = "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,4 +1,5 @@ fn main() {
 fn main() {
-    let x = 1;
+    let x = 11;
+    let y = 2;
     let z = 3;
 }
@@ -10,4 +11,3 @@ fn other() {
 fn other() {
-    let a = 1;
     let b = 2;
     let c = 3;
@@ -20,3 +20,3 @@ fn third() {
 fn third() {
-    let p = 1;
+    let p = 2;
 }
";

    #[test]
    fn headers_are_recomputed_from_the_hunks_before_them() {
        // Removing one line in each of the first two hunks moves the third one up
        // by two, and the section text of every header stays where it was.
        assert_eq!(
            staged(THREE_HUNKS, &[(0, &[1]), (1, &[1]), (2, &[2])]),
            "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,4 +1,3 @@ fn main() {
 fn main() {
-    let x = 1;
     let z = 3;
 }
@@ -10,4 +9,3 @@ fn other() {
 fn other() {
-    let a = 1;
     let b = 2;
     let c = 3;
@@ -20,3 +18,4 @@ fn third() {
 fn third() {
     let p = 1;
+    let p = 2;
 }
"
        );
        // Adding two lines in the first hunk and removing none of them moves the
        // other two down instead.
        assert_eq!(
            staged(THREE_HUNKS, &[(0, &[2, 3]), (1, &[1]), (2, &[2])]),
            "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,4 +1,6 @@ fn main() {
 fn main() {
     let x = 1;
+    let x = 11;
+    let y = 2;
     let z = 3;
 }
@@ -10,4 +12,3 @@ fn other() {
 fn other() {
-    let a = 1;
     let b = 2;
     let c = 3;
@@ -20,3 +21,4 @@ fn third() {
 fn third() {
     let p = 1;
+    let p = 2;
 }
"
        );
    }

    #[test]
    fn a_count_of_one_is_left_out_of_the_header() {
        let patch = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -3 +3,2 @@ fn main() {
-before
+after
+extra
";
        // One removed line and nothing added, so the new side is empty: `+3,0`.
        assert_eq!(
            staged(patch, &[(0, &[0])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -3 +3,0 @@ fn main() {
-before
"
        );
        // The removed line as context behind one added line.
        assert_eq!(
            staged(patch, &[(0, &[1])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -3 +3,2 @@ fn main() {
 before
+after
"
        );
        // Both added lines, which is the hunk as it was printed.
        assert_eq!(
            staged(patch, &[(0, &[1, 2])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -3 +3,3 @@ fn main() {
 before
+after
+extra
"
        );
    }

    #[test]
    fn a_new_file_keeps_its_mode_and_the_selected_additions() {
        let patch = "\
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,3 @@
+one
+two
+three
";
        assert_eq!(
            staged(patch, &[(0, &[1])]),
            "\
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/new.txt
@@ -0,0 +1 @@
+two
"
        );
    }

    #[test]
    fn a_deleted_file_keeps_the_selected_deletations() {
        let patch = "\
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 2222222..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,3 +0,0 @@
-one
-two
-three
";
        // Lines are left, so the file is modified rather than deleted and the
        // header says so: Git refuses a deleted file that still has contents.
        assert_eq!(
            staged(patch, &[(0, &[1])]),
            "\
diff --git a/gone.txt b/gone.txt
index 2222222..0000000
--- a/gone.txt
+++ b/gone.txt
@@ -1,3 +1,2 @@
 one
-two
 three
"
        );
        // Every line selected is the deletion Git printed, header and all.
        assert_eq!(
            staged(patch, &[(0, &[0, 1, 2])]),
            "\
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 2222222..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,3 +1,0 @@
-one
-two
-three
"
        );
    }

    #[test]
    fn an_unselected_deletion_becomes_context_byte_for_byte() {
        let patch = b"\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,3 @@
 keep
-gone  \t
+added
 keep
";
        let built = partial_patch(patch, &selection(&[(0, &[2])]), SelectionSide::Stage).unwrap();
        // The line that was removed stays, so the new side has one line more
        // than the old one.
        assert_eq!(
            built.as_slice(),
            b"\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,4 @@
 keep
 gone  \t
+added
 keep
"
        );
    }

    #[test]
    fn a_hunk_with_nothing_selected_disappears() {
        // Only the third hunk has a selected line, so the patch has one hunk and
        // its position is the one the two dropped hunks left it at.
        assert_eq!(
            staged(THREE_HUNKS, &[(2, &[2])]),
            "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -20,3 +20,4 @@ fn third() {
 fn third() {
     let p = 1;
+    let p = 2;
 }
"
        );
    }

    #[test]
    fn a_selection_that_names_no_change_is_refused() {
        // A context line: in range, but on both sides of the file.
        let error = refused(SelectionSide::Stage, THREE_HUNKS, &[(0, &[0])]);
        assert!(
            matches!(&error, SelectionError::NotMappable(reason) if reason.contains("context line")),
            "{error}"
        );
        // A line past the end of its hunk, and a hunk the patch does not have.
        for entries in [
            &[(0usize, &[9usize][..])][..],
            &[(3usize, &[0usize][..])][..],
        ] {
            let error = refused(SelectionSide::Stage, THREE_HUNKS, entries);
            assert!(
                matches!(&error, SelectionError::NotMappable(reason) if reason.contains("does not have")),
                "{entries:?}: {error}"
            );
        }
        // A hunk named twice, and hunks out of order.
        let twice = [(0usize, &[1usize][..]), (0, &[2usize])];
        assert!(
            matches!(
                refused(SelectionSide::Stage, THREE_HUNKS, &twice),
                SelectionError::NotMappable(_)
            ),
            "a hunk named twice"
        );
        let backwards = [(1usize, &[1usize][..]), (0, &[1usize])];
        assert!(
            matches!(
                refused(SelectionSide::Stage, THREE_HUNKS, &backwards),
                SelectionError::NotMappable(_)
            ),
            "hunks out of order"
        );
        // The same selection read from the other side is refused the same way.
        assert!(
            matches!(
                refused(SelectionSide::Unstage, THREE_HUNKS, &[(0, &[0])]),
                SelectionError::NotMappable(_)
            ),
            "a context line on the reverse side"
        );
        // A line named twice is selected once, and the order is the order the
        // lines were clicked in.
        assert_eq!(
            staged(THREE_HUNKS, &[(0, &[3, 2, 3])]),
            staged(THREE_HUNKS, &[(0, &[2, 3])])
        );
    }

    #[test]
    fn a_marker_is_not_a_line_to_select() {
        let patch = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,2 +1,2 @@
 keep
-gone
\\ No newline at end of file
+added
";
        // Two body lines behind the context line, so the highest index is `2`.
        assert_eq!(staged(patch, &[(0, &[1, 2])]), patch);
        assert!(matches!(
            refused(SelectionSide::Stage, patch, &[(0, &[3])]),
            SelectionError::NotMappable(_)
        ));
        assert!(matches!(
            refused(SelectionSide::Discard, patch, &[(0, &[3])]),
            SelectionError::NotMappable(_)
        ));
    }

    #[test]
    fn an_empty_selection_is_empty() {
        let hunk = |hunk: usize| HunkSelection {
            hunk,
            lines: Vec::new(),
        };
        for side in [
            SelectionSide::Stage,
            SelectionSide::Unstage,
            SelectionSide::Discard,
        ] {
            for selection in [
                LineSelection::default(),
                LineSelection {
                    hunks: vec![hunk(0)],
                },
                LineSelection {
                    hunks: vec![hunk(0), hunk(1)],
                },
            ] {
                let error = partial_patch(THREE_HUNKS.as_bytes(), &selection, side).unwrap_err();
                assert!(
                    matches!(error, SelectionError::Empty),
                    "{side:?} {selection:?}: {error}"
                );
                assert_eq!(
                    error.to_string(),
                    "No line was selected; no Git command was run"
                );
            }
        }
    }

    #[test]
    fn a_file_whose_changes_are_not_lines_is_whole_file_only() {
        for (patch, expected) in [
            // Binary, however Git announces it.
            (
                "\
diff --git a/logo.png b/logo.png
index 1111111..2222222 100644
Binary files a/logo.png and b/logo.png differ
",
                "binary",
            ),
            (
                "\
diff --git a/logo.png b/logo.png
index 1111111..2222222 100644
GIT binary patch
literal 12
",
                "binary",
            ),
            // A rename, a copy and a rewrite.
            (
                "\
diff --git a/old.txt b/new.txt
similarity index 100%
rename from old.txt
rename to new.txt
",
                "renamed",
            ),
            (
                "diff --git a/old.txt b/new.txt\ncopy from old.txt\n",
                "renamed",
            ),
            (
                "diff --git a/old.txt b/new.txt\ndissimilarity index 90%\n",
                "renamed",
            ),
            // A mode change.
            (
                "diff --git a/f.txt b/f.txt\nold mode 100644\nnew mode 100755\n",
                "mode of the file",
            ),
            // A symlink and a submodule, new or deleted.
            (
                "diff --git a/link b/link\nnew file mode 120000\n",
                "symlink",
            ),
            (
                "diff --git a/sub b/sub\ndeleted file mode 160000\n",
                "submodule",
            ),
        ] {
            for side in [
                SelectionSide::Stage,
                SelectionSide::Unstage,
                SelectionSide::Discard,
            ] {
                let error = refused(side, patch, &[(0, &[0])]);
                assert!(
                    matches!(&error, SelectionError::WholeFileOnly(reason) if reason.contains(expected)),
                    "{side:?} {patch}: {error}"
                );
                assert!(error.to_string().ends_with('.'), "{error}");
            }
        }
        // A header line this client cannot read is no whole-file change but a
        // patch it cannot rebuild.
        let error = refused(
            SelectionSide::Stage,
            "diff --git a/f.txt b/f.txt\nweird header\n",
            &[(0, &[0])],
        );
        assert!(matches!(error, SelectionError::NotMappable(_)), "{error}");
    }

    #[test]
    fn a_marker_travels_with_the_line_it_belongs_to() {
        // The old file ends without a newline and the new one gains it.
        let gains_newline = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,3 @@
 a
 b
-c
\\ No newline at end of file
+c
";
        // Both lines selected is the hunk Git printed.
        assert_eq!(staged(gains_newline, &[(0, &[2, 3])]), gains_newline);
        // The removed line alone: a file that ends one line earlier, with the
        // newline the line before it already had.
        assert_eq!(
            staged(gains_newline, &[(0, &[2])]),
            "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,2 @@
 a
 b
-c
\\ No newline at end of file
"
        );
        // Only the added line cannot be had: the removed line would become
        // context, its marker would say the new file ends there, and the line
        // behind it says it does not.
        assert_eq!(
            refused(SelectionSide::Stage, gains_newline, &[(0, &[3])]).to_string(),
            "The last line of the file changes its line ending here; stage the whole hunk \
             instead."
        );

        // The new file ends without a newline behind the line it adds, so
        // selecting that line keeps both of them, in that order.
        let loses_newline = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,4 @@
 a
 b
 c
+d
\\ No newline at end of file
";
        assert_eq!(staged(loses_newline, &[(0, &[3])]), loses_newline);
        // An unselected addition takes its marker with it.
        let two_additions = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,5 @@
 a
 b
 c
+d
+e
\\ No newline at end of file
";
        assert_eq!(
            staged(two_additions, &[(0, &[3])]),
            "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,4 @@
 a
 b
 c
+d
"
        );
    }

    #[test]
    fn a_marker_behind_context_ends_the_hunk() {
        // A line added above a last line that ends without a newline: the marker
        // behind the context line is the last line of the hunk and stays there.
        let patch = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,4 +1,5 @@
 x
 a
 b
+new
 c
\\ No newline at end of file
";
        assert_eq!(staged(patch, &[(0, &[3])]), patch);
        // A marker behind an added line with anything after it is no file Git
        // could write, so it is refused however it came about.
        let impossible = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,4 @@
 a
 b
+c
\\ No newline at end of file
+d
";
        assert!(matches!(
            refused(SelectionSide::Stage, impossible, &[(0, &[2, 3])]),
            SelectionError::NotMappable(_)
        ));
        // A marker no line can carry is refused as it is read.
        let orphan = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,1 +1,1 @@
\\ No newline at end of file
+c
";
        assert_eq!(
            refused(SelectionSide::Stage, orphan, &[(0, &[1])]).to_string(),
            "The patch says a line ends without a newline where no line can carry it."
        );
        // So is a second marker behind the same line.
        let twice = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,1 +1,1 @@
-c
\\ No newline at end of file
\\ No newline at end of file
";
        assert_eq!(
            refused(SelectionSide::Stage, twice, &[(0, &[0])]).to_string(),
            "The patch says a line ends without a newline where no line can carry it."
        );
    }

    #[test]
    fn a_patch_without_context_starts_one_line_further_on() {
        // The `@@ -2,0 +3 @@` of a patch printed with `--unified=0`: the old side
        // is empty, so the new side names the line the additions go after.
        let patch = "\
diff --git a/f.txt b/f.txt
index a52ef27..395dae5 100644
--- a/f.txt
+++ b/f.txt
@@ -2,0 +3 @@ l1
+INS1
@@ -5,0 +7 @@ l5
+INS2
";
        assert_eq!(staged(patch, &[(0, &[0]), (1, &[0])]), patch);
        // Only the second insertion: the first one is gone, so it starts one line
        // higher, and the section text still names the line before it.
        assert_eq!(
            staged(patch, &[(1, &[0])]),
            "\
diff --git a/f.txt b/f.txt
index a52ef27..395dae5 100644
--- a/f.txt
+++ b/f.txt
@@ -5,0 +6 @@ l5
+INS2
"
        );
    }

    #[test]
    fn repeated_lines_keep_their_positions() {
        // Lines that read the same: the second removed and the first added one
        // are the ones selected, and the patch that comes out still says so,
        // because a line is its index and not its text.
        let patch = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,4 +1,4 @@
 same
-same
-same
+same
+same
 same
";
        assert_eq!(
            staged(patch, &[(0, &[2, 3])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,4 +1,4 @@
 same
 same
-same
+same
 same
"
        );
        // The second removed line alone: the one before it stays as context.
        assert_eq!(
            staged(patch, &[(0, &[2])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,4 +1,3 @@
 same
 same
-same
 same
"
        );
    }

    #[test]
    fn bytes_that_are_not_text_survive() {
        // A file with CRLF line endings and content that is not UTF-8, byte for
        // byte, whichever way the selection goes. Each line of the fixture ends
        // in `\r`, which the newline of the source turns into `\r\n`.
        let patch = b"\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,3 @@
 keep\r
-gone\xff\r
+added\xfe\r
 keep\r
";
        let added = partial_patch(patch, &selection(&[(0, &[2])]), SelectionSide::Stage).unwrap();
        assert_eq!(
            added.as_slice(),
            b"\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,4 @@
 keep\r
 gone\xff\r
+added\xfe\r
 keep\r
"
        );
        let removed = partial_patch(patch, &selection(&[(0, &[1])]), SelectionSide::Stage).unwrap();
        assert_eq!(
            removed.as_slice(),
            b"\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,2 @@
 keep\r
-gone\xff\r
 keep\r
"
        );
        // The same two selections the other way round, which is the change the
        // file the patch ends on is put through: the added line goes, and every
        // byte of the lines around it stays.
        let discarded =
            partial_patch(patch, &selection(&[(0, &[2])]), SelectionSide::Discard).unwrap();
        assert_eq!(
            discarded.as_slice(),
            b"\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,2 @@
 keep\r
-added\xfe\r
 keep\r
"
        );
        let restored =
            partial_patch(patch, &selection(&[(0, &[1])]), SelectionSide::Discard).unwrap();
        assert_eq!(
            restored.as_slice(),
            b"\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,4 @@
 keep\r
+gone\xff\r
 added\xfe\r
 keep\r
"
        );
    }

    #[test]
    fn a_patch_that_stops_midsentence_stops_there() {
        // A line no hunk can hold ends the patch the way Git's own parser ends
        // it, so nothing after it is read as a line of this file.
        let patch = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,2 +1,2 @@
 keep
-gone
+added
diff --git a/other.txt b/other.txt
@@ -1,1 +1,1 @@
-other
+changed
";
        assert_eq!(
            staged(patch, &[(0, &[1, 2])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,2 +1,2 @@
 keep
-gone
+added
"
        );
    }

    #[test]
    fn a_hunk_header_that_does_not_read_is_refused() {
        for header in ["@@ -1.2 +1 @@", "@@ x +1 @@", "@@ -1 +1", "@@ -1, +1 @@"] {
            let patch = format!(
                "diff --git a/f.txt b/f.txt\nindex 1111111..2222222 100644\n--- a/f.txt\n+++ b/f.txt\n{header}\n-gone\n"
            );
            for side in [
                SelectionSide::Stage,
                SelectionSide::Unstage,
                SelectionSide::Discard,
            ] {
                let error = refused(side, &patch, &[(0, &[0])]);
                assert!(
                    matches!(&error, SelectionError::NotMappable(reason) if reason.contains("hunk header")),
                    "{side:?} {header}: {error}"
                );
            }
        }
    }

    #[test]
    fn the_timestamp_is_a_utc_file_name() {
        assert_eq!(time_of(0), "19700101-000000");
        assert_eq!(time_of(1_000_000_000), "20010909-014640");
        assert_eq!(time_of(1_700_000_000), "20231114-221320");
        // The leap day of 2024, and the last minute of that year.
        assert_eq!(time_of(1_709_164_800), "20240229-000000");
        assert_eq!(time_of(1_735_689_599), "20241231-235959");
        let (year, month, day, hour, minute, second) = civil(1_700_000_000);
        assert_eq!(
            (year, month, day, hour, minute, second),
            (2023, 11, 14, 22, 13, 20)
        );
    }

    /// [`timestamp`] of a moment rather than of now.
    fn time_of(seconds: u64) -> String {
        format_time(civil(seconds))
    }

    #[test]
    fn messages_count_lines_and_name_the_side() {
        for (side, verb) in [
            (SelectionSide::Stage, "Staged"),
            (SelectionSide::Unstage, "Unstaged"),
            (SelectionSide::Discard, "Discarded"),
        ] {
            let request = SelectionRequest {
                side,
                path: GitPath::from("notes.txt"),
                selection: LineSelection::default(),
                context: PatchContext::Lines(3),
                fingerprint: 0,
            };
            let one = Built {
                bytes: Vec::new(),
                lines: 1,
                hunks: 1,
            };
            assert_eq!(
                report(&request, &one, None).message,
                format!("{verb} 1 line of notes.txt")
            );
            let two = Built {
                bytes: Vec::new(),
                lines: 2,
                hunks: 1,
            };
            assert_eq!(
                report(&request, &two, None).message,
                format!("{verb} 2 lines of notes.txt")
            );
        }
    }

    #[test]
    fn errors_read_as_one_line_each() {
        for (error, expected) in [
            (
                SelectionError::Empty,
                "No line was selected; no Git command was run",
            ),
            (
                SelectionError::Stale,
                "The file changed since its patch was read; nothing was applied",
            ),
            (
                SelectionError::Refused("error: patch failed".to_string()),
                "git apply refused the patch: error: patch failed",
            ),
            (
                SelectionError::Backup("disk full".to_string()),
                "The discarded lines could not be saved, so nothing was applied: disk full",
            ),
            (SelectionError::WholeFileOnly(BINARY.to_string()), BINARY),
            (
                SelectionError::Git(GitFailure::new("git apply", "does not apply")),
                "git apply: does not apply",
            ),
        ] {
            assert_eq!(error.to_string(), expected);
            assert!(!error.to_string().contains('\n'));
        }
    }

    #[test]
    fn a_reverse_patch_starts_where_the_shown_hunk_ends() {
        // The change of the first hunk, taken back out of the file its patch
        // ends on: that file is the old side, it starts exactly where the shown
        // hunk started on its new side, and the addition that was not selected is
        // a line of it still. The removal comes back before the addition it
        // replaced, which is the order the shown hunk printed them in.
        assert_eq!(
            reversed(THREE_HUNKS, &[(0, &[1, 2])]),
            "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,5 +1,5 @@ fn main() {
 fn main() {
+    let x = 1;
-    let x = 11;
     let y = 2;
     let z = 3;
 }
"
        );
        // Two hunks: the first one loses a line, so the new side of the second
        // starts one line higher, while its old side — the file as it is now —
        // does not move at all.
        assert_eq!(
            reversed(THREE_HUNKS, &[(0, &[2]), (1, &[1])]),
            "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,5 +1,4 @@ fn main() {
 fn main() {
-    let x = 11;
     let y = 2;
     let z = 3;
 }
@@ -11,3 +10,4 @@ fn other() {
 fn other() {
+    let a = 1;
     let b = 2;
     let c = 3;
"
        );
        // A hunk nothing was selected in is no change at all, and the one hunk
        // that is left sits where the file it applies to has it.
        assert_eq!(
            reversed(THREE_HUNKS, &[(2, &[2])]),
            "\
diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -20,3 +20,2 @@ fn third() {
 fn third() {
-    let p = 2;
 }
"
        );
    }

    #[test]
    fn an_unselected_addition_is_a_line_of_the_file_on_the_reverse_side() {
        // Two added lines in one hunk and only the first is taken out: the second
        // one is context, at the position it has in the file. A reverse of the
        // staging patch would have dropped it and named the line one off.
        let patch = "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,3 +1,5 @@
 a
 b
 c
+d
+e
";
        assert_eq!(
            reversed(patch, &[(0, &[3])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,5 +1,4 @@
 a
 b
 c
-d
 e
"
        );
        // Both of them, which leaves the file the shown patch started from.
        assert_eq!(
            reversed(patch, &[(0, &[3, 4])]),
            "\
diff --git a/f.txt b/f.txt
index 1111111..2222222 100644
--- a/f.txt
+++ b/f.txt
@@ -1,5 +1,3 @@
 a
 b
 c
-d
-e
"
        );
    }

    #[test]
    fn a_reverse_hunk_that_holds_nothing_names_the_line_it_goes_after() {
        // Two removals the patch printed without context: the file it ends on has
        // no line where either of them was, so the hunk that puts one back names
        // the line it goes after, one further on, and so does the new side.
        let patch = "\
diff --git a/f.txt b/f.txt
index a52ef27..395dae5 100644
--- a/f.txt
+++ b/f.txt
@@ -2 +1,0 @@ l1
-INS1
@@ -5 +3,0 @@ l3
-INS2
";
        assert_eq!(
            reversed(patch, &[(1, &[0])]),
            "\
diff --git a/f.txt b/f.txt
index a52ef27..395dae5 100644
--- a/f.txt
+++ b/f.txt
@@ -3,0 +4 @@ l3
+INS2
"
        );
        // Both of them: the second hunk starts one line lower, past the line the
        // first one put back. The section text of each header stays where it was.
        assert_eq!(
            reversed(patch, &[(0, &[0]), (1, &[0])]),
            "\
diff --git a/f.txt b/f.txt
index a52ef27..395dae5 100644
--- a/f.txt
+++ b/f.txt
@@ -1,0 +2 @@ l1
+INS1
@@ -3,0 +5 @@ l3
+INS2
"
        );
    }

    #[test]
    fn a_new_file_is_unstaged_as_a_modification_or_as_a_deletion() {
        let patch = "\
diff --git a/new.txt b/new.txt
new file mode 100644
index 0000000..1111111
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,3 @@
+one
+two
+three
";
        // The lines that stay are the file the patch starts from, so it is a
        // modification of a file that exists; `new file mode` and the `index`
        // line, which name a blob nothing holds any more, go. Git refuses the
        // reverse of a patch that creates a file whenever lines remain.
        assert_eq!(
            reversed(patch, &[(0, &[1])]),
            "\
diff --git a/new.txt b/new.txt
--- a/new.txt
+++ b/new.txt
@@ -1,3 +1,2 @@
 one
-two
 three
"
        );
        // Every line taken out is the file gone, which Git takes as the deletion
        // it is, with the mode the shown patch gave the file.
        assert_eq!(
            reversed(patch, &[(0, &[0, 1, 2])]),
            "\
diff --git a/new.txt b/new.txt
deleted file mode 100644
--- a/new.txt
+++ /dev/null
@@ -1,3 +0,0 @@
-one
-two
-three
"
        );
        // The two count what they apply: three selected lines in one hunk.
        assert_eq!(
            counted(SelectionSide::Unstage, patch, &[(0, &[0, 1, 2])]),
            (3, 1)
        );
        assert_eq!(counted(SelectionSide::Unstage, patch, &[(0, &[1])]), (1, 1));
    }

    #[test]
    fn a_deleted_file_is_unstaged_as_a_file_created_anew() {
        let patch = "\
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 2222222..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,3 +0,0 @@
-one
-two
-three
";
        // The index holds nothing of a deleted file, so what comes back is the
        // whole of the new file: one hunk that adds the selected lines, and the
        // rest of the removal stays made.
        assert_eq!(
            reversed(patch, &[(0, &[0, 2])]),
            "\
diff --git a/gone.txt b/gone.txt
new file mode 100644
--- /dev/null
+++ b/gone.txt
@@ -0,0 +1,2 @@
+one
+three
"
        );
        // Every line selected is the file back as it was.
        assert_eq!(
            reversed(patch, &[(0, &[0, 1, 2])]),
            "\
diff --git a/gone.txt b/gone.txt
new file mode 100644
--- /dev/null
+++ b/gone.txt
@@ -0,0 +1,3 @@
+one
+two
+three
"
        );
        // Several hunks of a removal are one hunk here, because a file created
        // anew has nothing around its lines to be context to.
        let scattered = "\
diff --git a/gone.txt b/gone.txt
deleted file mode 100755
index 2222222..0000000
--- a/gone.txt
+++ /dev/null
@@ -1,3 +0,0 @@
-one
-two
-three
@@ -6,2 +0,0 @@
-six
-seven
";
        assert_eq!(
            reversed(scattered, &[(0, &[1]), (1, &[0, 1])]),
            "\
diff --git a/gone.txt b/gone.txt
new file mode 100755
--- /dev/null
+++ b/gone.txt
@@ -0,0 +1,3 @@
+two
+six
+seven
"
        );
        assert_eq!(
            counted(
                SelectionSide::Unstage,
                scattered,
                &[(0, &[1]), (1, &[0, 1])]
            ),
            (3, 1)
        );
    }

    #[test]
    fn a_marker_travels_with_its_line_on_the_reverse_side() {
        // The file the patch ends on ends without a newline behind the line it
        // adds; taking that line out leaves the marker behind the deletion, which
        // is now the last line of the old file and says exactly that.
        let loses_newline = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,4 @@
 a
 b
 c
+d
\\ No newline at end of file
";
        assert_eq!(
            reversed(loses_newline, &[(0, &[3])]),
            "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,4 +1,3 @@
 a
 b
 c
-d
\\ No newline at end of file
"
        );
        // An addition that is not selected keeps the marker where it was, behind
        // the last line of the hunk.
        let two_additions = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,5 @@
 a
 b
 c
+d
+e
\\ No newline at end of file
";
        assert_eq!(
            reversed(two_additions, &[(0, &[3])]),
            "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,5 +1,4 @@
 a
 b
 c
-d
 e
\\ No newline at end of file
"
        );
        // The old file of the shown patch ends without a newline and its new one
        // gains one. Taking out only the added line leaves the removal made, so
        // the marker goes with the line that is on no side of the change.
        let gains_newline = "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,3 @@
 a
 b
-c
\\ No newline at end of file
+c
";
        assert_eq!(
            reversed(gains_newline, &[(0, &[3])]),
            "\
diff --git a/n.txt b/n.txt
index 1111111..2222222 100644
--- a/n.txt
+++ b/n.txt
@@ -1,3 +1,2 @@
 a
 b
-c
"
        );
        // Both lines put the marker behind a line that is not the last one of
        // the hunk, which describes no file Git could write.
        for entries in [&[(0usize, &[2usize][..])][..], &[(0usize, &[2, 3][..])][..]] {
            assert_eq!(
                refused(SelectionSide::Unstage, gains_newline, entries).to_string(),
                "The last line of the file changes its line ending here; stage the whole hunk \
                 instead.",
                "{entries:?}"
            );
        }
    }

    #[test]
    fn a_file_whose_name_cannot_be_read_is_refused_on_both_sides() {
        // A deletion with no `--- a/…` line to take the file's name from: the
        // patch written the other way round prints that name on its `+++` line
        // and has nothing to print.
        let nameless = "diff --git a/g.txt b/g.txt\ndeleted file mode 100644\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-gone\n-also\n";
        assert_eq!(
            refused(SelectionSide::Unstage, nameless, &[(0, &[0])]).to_string(),
            "The patch deletes a file whose name this client cannot read"
        );
        // A modification of a deletion needs the name for its `+++` line too,
        // and the deletion of the whole file, as it was printed, does not.
        assert_eq!(
            refused(SelectionSide::Stage, nameless, &[(0, &[0])]).to_string(),
            "The patch deletes a file whose name this client cannot read"
        );
        // Every line of it is the deletion as it was printed, header and all;
        // the new side of a hunk that holds nothing names the line its lines go
        // after, one further on, the way it does for every other hunk.
        assert_eq!(
            staged(nameless, &[(0, &[0, 1])]),
            "diff --git a/g.txt b/g.txt\ndeleted file mode 100644\n+++ /dev/null\n@@ -1,2 +1,0 @@\n-gone\n-also\n"
        );
        // A new file with no `+++ b/…` line, which the patch that unstages it
        // needs for its `---` line.
        let unnamed = "diff --git a/n.txt b/n.txt\nnew file mode 100644\n--- /dev/null\n@@ -0,0 +1 @@\n+one\n";
        assert_eq!(
            refused(SelectionSide::Unstage, unnamed, &[(0, &[0])]).to_string(),
            "The patch creates a file whose name this client cannot read"
        );
    }
}
