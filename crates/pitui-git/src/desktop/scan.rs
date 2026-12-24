//! Finding repositories under a source root: [`scan`] walks the directories
//! below a path the user picked and reports every Git repository in it, worktree
//! or bare.
//!
//! The walk reads directory listings and nothing else — no Git process runs here,
//! so a source root with hundreds of repositories costs one `stat` per entry.
//! A directory is a worktree when it holds a `.git` entry, which is a directory
//! in a normal repository and a file in a linked worktree; it is a bare
//! repository when it holds a `HEAD` file next to `objects` and `refs`
//! directories. A hit is never descended into, so a repository nested inside
//! another one is not the scan's to report.
//!
//! The walk is iterative, so a deep tree costs no stack, and it never follows a
//! link: on Unix a symlinked directory, on Windows a symlink or a junction. A
//! link is not a hit either, so a source root that links to a repository lists
//! the repository only where it really lies, and a link that points back up the
//! tree cannot turn the walk into a circle. Hidden directories and the
//! dependency and build trees in [`SKIPPED_DIRECTORY_NAMES`] are passed over
//! entirely.
//!
//! [`ScanLimits`] bounds the walk: [`ScanLimits::max_depth`] how deep it goes
//! and [`ScanLimits::max_entries`] how many directories it inspects before it
//! stops and reports [`ScanOutcome::truncated`]. A directory that cannot be read
//! costs one unit of [`ScanOutcome::skipped`] and nothing else — a source root
//! with one unreadable project still reports the other ninety-nine.

use std::{
    ffi::{OsStr, OsString},
    fmt, fs, io,
    path::{Path, PathBuf},
};

/// Directory names the walk never enters: dependency and build output trees hold
/// tens of thousands of directories and never a repository the user meant to
/// open. Compared byte for byte, so `Target` is walked while `target` is not.
/// Dot directories (`.venv`, `.cache`, `.idea`) need no entry here — a name that
/// starts with a dot is passed over by its own rule.
pub const SKIPPED_DIRECTORY_NAMES: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "dist",
    "vendor",
    "__pycache__",
    "Pods",
];

/// How far one walk goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanLimits {
    /// How deep below the root to walk. The root itself is depth `0`; a
    /// directory at this depth is still inspected for a hit, but nothing below
    /// it is visited.
    pub max_depth: usize,
    /// How many directories to inspect before the walk stops. The root counts.
    pub max_entries: usize,
}

impl Default for ScanLimits {
    /// Deep enough for `~/source/group/project`, bounded so a home directory
    /// with a stray `node_modules` cannot run for minutes.
    fn default() -> Self {
        Self {
            max_depth: 6,
            max_entries: 50_000,
        }
    }
}

/// What kind of repository a hit is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScanHitKind {
    /// A directory with a `.git` entry: a working tree.
    Worktree,
    /// A directory laid out like a git-dir, with no working tree of its own.
    Bare,
}

/// One repository the walk found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanHit {
    /// The directory that holds the repository, below the root that was given.
    pub path: PathBuf,
    /// Whether it is a working tree or a bare repository.
    pub kind: ScanHitKind,
}

/// What one walk found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanOutcome {
    /// Every repository found, ordered by path.
    pub hits: Vec<ScanHit>,
    /// The walk stopped at [`ScanLimits::max_entries`], so repositories below
    /// the directories it never reached are missing.
    pub truncated: bool,
    /// Directories that could not be read; they and everything below them are
    /// missing from [`ScanOutcome::hits`].
    pub skipped: usize,
}

/// How a scan did not run.
#[derive(Debug)]
pub enum ScanError {
    /// The root is missing, or is there but not a directory.
    NotADirectory(PathBuf),
    /// The root itself could not be examined. A directory below it that cannot
    /// be read is only counted, see [`ScanOutcome::skipped`].
    Io { path: PathBuf, error: io::Error },
}

impl fmt::Display for ScanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotADirectory(path) => write!(
                formatter,
                "{} is not a directory; nothing was scanned",
                path.display()
            ),
            Self::Io { path, error } => {
                write!(formatter, "{} could not be read: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for ScanError {}

/// Walks the directories below `root` and reports every repository in it.
///
/// The root has to be an existing directory. Below it the walk is depth-first
/// with the smallest name first, so the same tree is walked in the same order
/// every time and the entry limit always cuts at the same place; the hits come
/// back ordered by path either way. A hit is inspected but not entered, a link
/// is neither, and an unreadable directory is counted in
/// [`ScanOutcome::skipped`] instead of failing the walk.
pub fn scan(root: &Path, limits: &ScanLimits) -> Result<ScanOutcome, ScanError> {
    let metadata = fs::metadata(root).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => ScanError::NotADirectory(root.to_path_buf()),
        _ => ScanError::Io {
            path: root.to_path_buf(),
            error,
        },
    })?;
    if !metadata.is_dir() {
        return Err(ScanError::NotADirectory(root.to_path_buf()));
    }

    let mut hits = Vec::new();
    let mut truncated = false;
    let mut skipped = 0usize;
    let mut visited = 0usize;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((path, depth)) = stack.pop() {
        if visited >= limits.max_entries {
            truncated = true;
            break;
        }
        visited += 1;
        let entries = match read_entries(&path) {
            Ok(entries) => entries,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        if let Some(kind) = hit_kind(&entries) {
            hits.push(ScanHit { path, kind });
            continue;
        }
        // A directory at the depth limit is inspected, as above, but nothing
        // below it is visited.
        if depth >= limits.max_depth {
            continue;
        }
        // Reversed, so the name that sorts first is the first one popped.
        for entry in entries.into_iter().rev() {
            if entry.kind == EntryKind::Directory && !skipped_name(&entry.name) {
                stack.push((path.join(&entry.name), depth + 1));
            }
        }
    }
    hits.sort_by(|one, other| one.path.cmp(&other.path));
    Ok(ScanOutcome {
        hits,
        truncated,
        skipped,
    })
}

/// One entry of a directory listing, with what it is.
struct Entry {
    name: OsString,
    kind: EntryKind,
}

/// What an entry is, judged without following a link. A link is
/// [`EntryKind::Other`]: not a directory the walk may enter, and not the file a
/// bare repository is recognised by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EntryKind {
    Directory,
    File,
    Other,
}

/// The entries of `path` ordered by name, so two walks of an unchanged tree read
/// the same listing in the same order.
fn read_entries(path: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        entries.push(Entry {
            name: entry.file_name(),
            kind: entry_kind(&entry)?,
        });
    }
    entries.sort_by(|one, other| one.name.cmp(&other.name));
    Ok(entries)
}

fn entry_kind(entry: &fs::DirEntry) -> io::Result<EntryKind> {
    // `DirEntry::file_type` reports the entry itself, not what it points at,
    // which is what keeps the walk inside the source root.
    let listed = entry.file_type()?;
    if listed.is_symlink() {
        return Ok(EntryKind::Other);
    }
    match kind_of(listed) {
        // Some filesystems report no kind in the listing; one look at the entry
        // itself, which still follows no link, tells.
        EntryKind::Other => Ok(kind_of(fs::symlink_metadata(entry.path())?.file_type())),
        kind => Ok(kind),
    }
}

fn kind_of(file_type: fs::FileType) -> EntryKind {
    if file_type.is_dir() {
        EntryKind::Directory
    } else if file_type.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

/// Whether the entries of a directory make it a repository. A `.git` entry wins
/// over the bare layout: a repository that holds both is a working tree whose
/// `.git` is a file, and the bare layout it also matches belongs to another.
fn hit_kind(entries: &[Entry]) -> Option<ScanHitKind> {
    if entries.iter().any(|entry| entry.name == ".git") {
        return Some(ScanHitKind::Worktree);
    }
    let holds = |name: &str, kind: EntryKind| {
        entries
            .iter()
            .any(|entry| entry.name == name && entry.kind == kind)
    };
    (holds("HEAD", EntryKind::File)
        && holds("objects", EntryKind::Directory)
        && holds("refs", EntryKind::Directory))
    .then_some(ScanHitKind::Bare)
}

/// Whether a directory is passed over: a hidden one, or one of the dependency
/// and output trees in [`SKIPPED_DIRECTORY_NAMES`].
fn skipped_name(name: &OsStr) -> bool {
    if name.as_encoded_bytes().first() == Some(&b'.') {
        return true;
    }
    name.to_str()
        .is_some_and(|name| SKIPPED_DIRECTORY_NAMES.contains(&name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: OsString::from(name),
            kind,
        }
    }

    #[test]
    fn limits_default_to_a_walk_that_reaches_a_nested_project() {
        assert_eq!(
            ScanLimits::default(),
            ScanLimits {
                max_depth: 6,
                max_entries: 50_000,
            }
        );
    }

    #[test]
    fn a_dot_git_entry_of_either_kind_is_a_worktree() {
        let directory = entry(".git", EntryKind::Directory);
        assert_eq!(hit_kind(&[directory]), Some(ScanHitKind::Worktree));

        // A linked worktree holds a file naming the git-dir instead.
        let file = entry(".git", EntryKind::File);
        assert_eq!(hit_kind(&[file]), Some(ScanHitKind::Worktree));
    }

    #[test]
    fn head_objects_and_refs_make_a_bare_repository() {
        let bare = [
            entry("HEAD", EntryKind::File),
            entry("objects", EntryKind::Directory),
            entry("refs", EntryKind::Directory),
            entry("config", EntryKind::File),
        ];
        assert_eq!(hit_kind(&bare), Some(ScanHitKind::Bare));

        // One of the three missing, or a link where a directory is needed.
        assert_eq!(hit_kind(&bare[..2]), None);
        assert_eq!(
            hit_kind(&[
                entry("HEAD", EntryKind::File),
                entry("objects", EntryKind::Other),
                entry("refs", EntryKind::Directory),
            ]),
            None
        );
        // A worktree wins over the bare layout.
        assert_eq!(
            hit_kind(&[
                entry(".git", EntryKind::File),
                entry("HEAD", EntryKind::File),
                entry("objects", EntryKind::Directory),
                entry("refs", EntryKind::Directory),
            ]),
            Some(ScanHitKind::Worktree)
        );
    }

    #[test]
    fn an_ordinary_directory_is_no_hit_at_all() {
        let project = [
            entry("src", EntryKind::Directory),
            entry("Cargo.toml", EntryKind::File),
            entry("HEAD", EntryKind::File),
        ];
        assert_eq!(hit_kind(&project), None);
        assert_eq!(hit_kind(&[]), None);
    }

    #[test]
    fn hidden_and_dependency_directories_are_passed_over() {
        for name in [
            ".git",
            ".venv",
            ".idea",
            "node_modules",
            "target",
            "build",
            "dist",
            "vendor",
            "__pycache__",
            "Pods",
        ] {
            assert!(skipped_name(OsStr::new(name)), "{name}");
        }
        for name in ["src", "Target", "BUILD", "targets", "docs", "a.b"] {
            assert!(!skipped_name(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn the_skipped_list_names_nothing_twice_and_nothing_hidden() {
        let mut seen = std::collections::HashSet::new();
        for name in SKIPPED_DIRECTORY_NAMES {
            assert!(!name.is_empty(), "{name:?}");
            assert!(
                !name.starts_with('.'),
                "{name:?} is covered by the dot rule"
            );
            assert!(seen.insert(*name), "{name:?} is listed twice");
        }
    }
}
