//! The repository book: which repositories the user opened, how they are
//! grouped and where to look for more, kept under the user data directory.
//!
//! The book is the model behind the repository manager and nothing else: it
//! holds paths, it does not call Git and it does not draw. Three rules carry
//! the module. Nothing here deletes a directory — removing a repository
//! forgets the entry and leaves the files where they are. The file is only
//! ever replaced whole, a temporary file renamed over it, so a crash leaves
//! the old book or the new one, never half of either. And a file this app
//! cannot read is not destroyed either: one that is not a book is copied
//! aside (`.corrupt`, then `.corrupt.1`, …) before an empty book takes its
//! place, and one written by a newer app is left as it was, with a read-only
//! book in front of it.
//!
//! Paths are compared as written and never canonicalized: the book has to
//! answer a question about a repository that may not be on disk right now, so
//! nothing here looks at the filesystem to do it.

use std::cmp::Reverse;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::drafts::data_local_dir;

/// The `schema_version` this app writes, and the highest it can read.
pub const SCHEMA_VERSION: u32 = 1;

/// The book's file name, under `pitui` in the user data directory.
const BOOK_FILE_NAME: &str = "repositories.json";

/// One repository the user opened, and what the book remembers about it.
///
/// Times are unix seconds the caller supplies ([`Book::open`] takes `now`), so
/// nothing here reads a clock and a test can pass fixed numbers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    path: PathBuf,
    alias: Option<String>,
    group: Vec<String>,
    added_at: Option<u64>,
    last_opened_at: Option<u64>,
    open_count: u32,
}

impl Entry {
    /// Where the repository is, exactly as it was opened: a symlink and its
    /// target are two entries, and a path that is not on disk right now is
    /// still an entry.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The name the user gave this repository; `None` when it goes by its
    /// directory name.
    pub fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    /// The names of the groups the entry sits in, outermost first. Empty
    /// means it is in none.
    pub fn group(&self) -> &[String] {
        &self.group
    }

    /// When the entry was added to the book; `None` only for an entry read
    /// from a file that omitted it.
    pub fn added_at(&self) -> Option<u64> {
        self.added_at
    }

    /// When the repository was last opened; `None` when the book never saw it
    /// open, which is why [`Book::recent`] sorts such an entry last.
    pub fn last_opened_at(&self) -> Option<u64> {
        self.last_opened_at
    }

    /// How many times the repository was opened through the book.
    pub fn open_count(&self) -> u32 {
        self.open_count
    }

    /// Whether the lowercased `needle` appears in the alias, the path or the
    /// group path. [`Book::filter`] lowercases the query once for everybody.
    fn matches(&self, needle: &str) -> bool {
        self.alias
            .as_deref()
            .is_some_and(|alias| alias.to_lowercase().contains(needle))
            || self.path.to_string_lossy().to_lowercase().contains(needle)
            || self.group.join("/").to_lowercase().contains(needle)
    }
}

/// A named group of repositories; its children make the groups a forest.
///
/// A group is addressed by the names on the way to it — `["Team", "Core"]` —
/// never by a position or an id, so a path in the file is a path in the book.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Group {
    name: String,
    /// Missing in a file that predates a subgroup, so not an error.
    #[serde(default)]
    children: Vec<Group>,
}

impl Group {
    /// The group's name, trimmed when it was created or renamed.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The groups nested under this one, in the order they were created,
    /// with any that were lifted here by [`Book::delete_group`] at the end.
    pub fn children(&self) -> &[Group] {
        &self.children
    }

    /// The group `path` below this one; the empty path is this group itself.
    fn at(&self, path: &[String]) -> Option<&Group> {
        let Some((name, rest)) = path.split_first() else {
            return Some(self);
        };
        self.children
            .iter()
            .find(|child| child.name == *name)?
            .at(rest)
    }
}

/// Every repository the user opened, the groups they sit in and the
/// directories registered for scanning.
///
/// `writable` and `path` say where the book came from and are not part of its
/// content: [`PartialEq`] compares the source roots, groups and entries only,
/// so a book read back from a file equals the one that was saved into it.
#[derive(Clone, Debug, Eq)]
pub struct Book {
    source_roots: Vec<PathBuf>,
    groups: Vec<Group>,
    entries: Vec<Entry>,
    /// `false` for a book this app must not write back: one read from a file
    /// with a newer `schema_version`, or one with no data directory at all.
    writable: bool,
    path: Option<PathBuf>,
}

impl Default for Book {
    /// An empty book with no file behind it: [`Book::save`] has nowhere to go,
    /// while [`Book::save_to`] writes wherever it is told.
    fn default() -> Self {
        Self {
            source_roots: Vec::new(),
            groups: Vec::new(),
            entries: Vec::new(),
            writable: true,
            path: None,
        }
    }
}

impl PartialEq for Book {
    /// Content only: where each book was read from and whether it may be
    /// saved never make two equal books differ.
    fn eq(&self, other: &Self) -> bool {
        self.source_roots == other.source_roots
            && self.groups == other.groups
            && self.entries == other.entries
    }
}

/// How [`open`] found the book, and so what the app has to say about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LoadStatus {
    /// The file parsed and every entry in it was kept.
    Loaded,
    /// There was no file. The book is empty and its first save creates it.
    Missing,
    /// This machine has no user data directory (`HOME`, `LOCALAPPDATA` and
    /// `XDG_DATA_HOME` are all unset): the book lives in memory only and
    /// cannot be saved.
    NoDataDir,
    /// The file parsed as a whole, but `skipped` repository entries were
    /// invalid and dropped — no path, a field of the wrong type, a path that
    /// an earlier entry already used.
    Repaired { skipped: usize },
    /// The file is not JSON, not an object, has no positive whole-number
    /// `schema_version` or a malformed group tree. Its bytes went to `kept` (`.corrupt`, then
    /// `.corrupt.1`, …) before anything else happened, so nothing the user may
    /// still want is gone; the book is empty and writable. `kept` is `None`
    /// when that copy failed, and `reason` still says what was wrong.
    Corrupt {
        reason: String,
        kept: Option<PathBuf>,
    },
    /// The file was written with `found`, above what this app supports. The
    /// book is empty and read-only: saving would replace a file this app
    /// cannot read.
    TooNew { found: u32, supported: u32 },
}

/// A book and the story of where it came from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadOutcome {
    /// The book, empty unless a file could be read.
    pub book: Book,
    /// What happened to the file, for the app to report.
    pub status: LoadStatus,
    /// The file the book was read from and [`Book::save`] writes back to;
    /// `None` only when there is no data directory.
    pub path: Option<PathBuf>,
}

/// Reads the book from the data directory, `repositories.json` under it.
/// Nothing is written here, not even the directory: the book is only created by
/// [`Book::save`].
pub fn open() -> LoadOutcome {
    open_from(data_local_dir())
}

/// [`open`] over a data directory, so its "no data directory" rule is
/// testable without touching the process environment.
fn open_from(base: Option<PathBuf>) -> LoadOutcome {
    match base {
        Some(base) => load_at(book_in(&base)),
        None => LoadOutcome {
            book: Book::default().kept_at(None, false),
            status: LoadStatus::NoDataDir,
            path: None,
        },
    }
}

/// [`open`] over any file path, for the tests that keep a book in a temporary
/// directory: the book is read from `path` and [`Book::save`] writes it back
/// there.
#[cfg(test)]
pub(crate) fn load_from(path: &Path) -> LoadOutcome {
    load_at(path.to_path_buf())
}

/// Reads the book at `path`, which is also where it will be saved back to.
fn load_at(path: PathBuf) -> LoadOutcome {
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return LoadOutcome {
                book: Book::default().kept_at(Some(path.clone()), true),
                status: LoadStatus::Missing,
                path: Some(path),
            };
        }
        // Unreadable for another reason (permissions, a directory in the
        // way). There are no bytes to keep, so the book starts over; the file
        // itself is only replaced if the user then saves.
        Err(error) => {
            return LoadOutcome {
                book: Book::default().kept_at(Some(path.clone()), true),
                status: LoadStatus::Corrupt {
                    reason: format!("could not read {}: {error}", path.display()),
                    kept: None,
                },
                path: Some(path),
            };
        }
    };
    let (book, status) = match parse(&bytes) {
        Parsed::Book(book, 0) => (book, LoadStatus::Loaded),
        Parsed::Book(book, skipped) => (book, LoadStatus::Repaired { skipped }),
        Parsed::TooNew(found) => (
            Book::default(),
            LoadStatus::TooNew {
                found,
                supported: SCHEMA_VERSION,
            },
        ),
        Parsed::Corrupt(reason) => (
            Book::default(),
            LoadStatus::Corrupt {
                reason,
                kept: copy_aside(&path, &bytes),
            },
        ),
    };
    let writable = !matches!(status, LoadStatus::TooNew { .. });
    LoadOutcome {
        book: book.kept_at(Some(path.clone()), writable),
        status,
        path: Some(path),
    }
}

impl Book {
    /// The directories registered for scanning, in the order they were added
    /// and without a duplicate.
    pub fn source_roots(&self) -> &[PathBuf] {
        &self.source_roots
    }

    /// Registers a directory to scan. `false` when it is already there, and
    /// then the order it was added in is the order it stays in.
    pub fn add_source_root(&mut self, path: impl Into<PathBuf>) -> bool {
        let path = path.into();
        if self.source_roots.contains(&path) {
            return false;
        }
        self.source_roots.push(path);
        true
    }

    /// Forgets a source root; `false` when it was not registered. The
    /// directory itself is not touched.
    pub fn remove_source_root(&mut self, path: &Path) -> bool {
        let before = self.source_roots.len();
        self.source_roots.retain(|root| root != path);
        self.source_roots.len() != before
    }

    /// The top-level groups; the rest of the forest hangs under them.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// Whether a group sits at `path`. Names are trimmed before the lookup,
    /// so the path a group was created with is the path that finds it.
    pub fn group_exists(&self, path: &[String]) -> bool {
        normalized(path).is_some_and(|path| group_at(&self.groups, &path).is_some())
    }

    /// Creates the group at `path`, with any ancestor that is missing on the
    /// way. `false` — and nothing created — when the group is already there,
    /// when a name on the way is blank, or when the path is empty: the top
    /// level always exists and cannot be made.
    pub fn create_group(&mut self, path: &[String]) -> bool {
        let Some(path) = normalized(path).filter(|path| !path.is_empty()) else {
            return false;
        };
        if group_at(&self.groups, &path).is_some() {
            return false;
        }
        create_group_in(&mut self.groups, &path);
        true
    }

    /// Renames the group at `path` to `new_name`, trimmed. `false` when there
    /// is no such group, when the new name is blank, or when a sibling already
    /// has it — two groups on one path would make the path ambiguous. The
    /// entries under the group follow it, so nothing is orphaned.
    pub fn rename_group(&mut self, path: &[String], new_name: &str) -> bool {
        let Some(path) = normalized(path).filter(|path| !path.is_empty()) else {
            return false;
        };
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return false;
        }
        if !rename_group_in(&mut self.groups, &path, new_name) {
            return false;
        }
        for entry in &mut self.entries {
            if entry.group.len() >= path.len() && entry.group[..path.len()] == path[..] {
                entry.group[path.len() - 1] = new_name.to_owned();
            }
        }
        true
    }

    /// Removes the group at `path` and returns how many entries it held.
    ///
    /// Nothing under it is lost: the entries that were in the group move to
    /// its parent (to no group at all, for a top-level group), and its
    /// subgroups are lifted into the parent one level up. A lifted subgroup
    /// whose name the parent already has merges into that one, so a path
    /// still addresses exactly one group. `0` when there is no such group.
    pub fn delete_group(&mut self, path: &[String]) -> usize {
        let Some(path) = normalized(path) else {
            return 0;
        };
        if remove_group_in(&mut self.groups, &path).is_none() {
            return 0;
        }
        let mut moved = 0;
        for entry in &mut self.entries {
            if entry.group.len() < path.len() || entry.group[..path.len()] != path[..] {
                continue;
            }
            entry.group.remove(path.len() - 1);
            if entry.group.len() == path.len() - 1 {
                moved += 1;
            }
        }
        moved
    }

    /// How many repositories the book holds.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the book holds no repository at all.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entry for `path`, compared as written: a trailing separator is the
    /// same repository, a symlink and its target are two.
    pub fn get(&self, path: &Path) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    /// Records that `path` was opened at `now`: a new entry is added with
    /// `open_count` 1, an existing one is bumped and keeps its place in the
    /// book and its `added_at`.
    pub fn open(&mut self, path: impl Into<PathBuf>, now: u64) {
        let path = path.into();
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) {
            entry.last_opened_at = Some(now);
            entry.open_count = entry.open_count.saturating_add(1);
            return;
        }
        self.entries.push(Entry {
            path,
            alias: None,
            group: Vec::new(),
            added_at: Some(now),
            last_opened_at: Some(now),
            open_count: 1,
        });
    }

    /// Adds the repository at `path` without opening it: the entry is recorded
    /// with `added_at` `now`, no `last_opened_at` and `open_count` 0, which is
    /// what a scan or an import produces. Such an entry sorts last in
    /// [`Book::recent`] until it is opened for real. `false` — and nothing
    /// added — when the book already holds the path, so importing the same
    /// repositories twice changes nothing the second time.
    pub fn add(&mut self, path: impl Into<PathBuf>, now: u64) -> bool {
        let path = path.into();
        if self.get(&path).is_some() {
            return false;
        }
        self.entries.push(Entry {
            path,
            alias: None,
            group: Vec::new(),
            added_at: Some(now),
            last_opened_at: None,
            open_count: 0,
        });
        true
    }

    /// Forgets the repository at `path`; `false` when the book does not hold
    /// it. The directory stays where it is — the book only ever loses the
    /// entry.
    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.path != path);
        self.entries.len() != before
    }

    /// Points the entry at `old` — a repository that moved on disk — at `new`
    /// instead. The entry keeps its place in the book, alias, group and
    /// counters; only the path changes. `false` — and nothing changed — when
    /// the book does not hold `old`, or already holds `new`.
    pub fn relocate(&mut self, old: &Path, new: PathBuf) -> bool {
        if self.entries.iter().any(|entry| entry.path == new) {
            return false;
        }
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == old) else {
            return false;
        };
        entry.path = new;
        true
    }

    /// Gives the entry at `path` an alias, trimmed; a blank alias removes it.
    /// `false` when the book does not hold the entry.
    pub fn set_alias(&mut self, path: &Path, alias: Option<String>) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) else {
            return false;
        };
        entry.alias = clean_alias(alias);
        true
    }

    /// Moves the entry at `path` into `group` (`None` is no group at all).
    /// `false` — and nothing moved — when there is no such entry, or no such
    /// group, or a name on the way is blank.
    pub fn move_to_group(&mut self, path: &Path, group: Option<Vec<String>>) -> bool {
        let group = match group {
            Some(group) => {
                let Some(group) = normalized(&group) else {
                    return false;
                };
                if !self.group_exists(&group) {
                    return false;
                }
                group
            }
            None => Vec::new(),
        };
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) else {
            return false;
        };
        entry.group = group;
        true
    }

    /// The entries that were opened most recently, at most `limit` of them.
    /// Entries the book never saw open sort last, in book order, and so do
    /// entries opened at the very same second.
    pub fn recent(&self, limit: usize) -> Vec<&Entry> {
        let mut entries: Vec<&Entry> = self.entries.iter().collect();
        entries.sort_by_key(|entry| Reverse(entry.last_opened_at));
        entries.truncate(limit);
        entries
    }

    /// The entries whose alias, path or group path contains `query`, compared
    /// without regard to case (`ÜST` finds `üst`). A blank query is no filter:
    /// every entry comes back, in book order.
    pub fn filter(&self, query: &str) -> Vec<&Entry> {
        let query = query.trim();
        if query.is_empty() {
            return self.entries.iter().collect();
        }
        let needle = query.to_lowercase();
        self.entries
            .iter()
            .filter(|entry| entry.matches(&needle))
            .collect()
    }

    /// The entries directly in `group`, in book order; `None` is the entries
    /// in no group. An entry in a subgroup belongs to that subgroup — it is
    /// listed there and not once more under every ancestor — and a group
    /// nothing sits in lists nothing.
    pub fn entries_in(&self, group: Option<&[String]>) -> Vec<&Entry> {
        let wanted = match group {
            Some(group) => match normalized(group) {
                Some(group) => group,
                // A blank name addresses no group at all.
                None => return Vec::new(),
            },
            None => Vec::new(),
        };
        self.entries
            .iter()
            .filter(|entry| entry.group == wanted)
            .collect()
    }

    /// The file the book is saved to by [`Book::save`]; `None` for a book with
    /// no data directory behind it.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether [`Book::save`] may write the book back: `false` for a file
    /// written by a newer app and for a book with no data directory.
    pub fn writable(&self) -> bool {
        self.writable
    }

    /// Saves the book over the file it was read from, through a temporary
    /// file renamed into its place. `PermissionDenied` when the book is
    /// read-only, `NotFound` when it has no file to go to.
    pub fn save(&self) -> io::Result<()> {
        if !self.writable {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the book is read-only",
            ));
        }
        let path = self.path.as_deref().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "the book has no file to save to")
        })?;
        self.save_to(path)
    }

    /// Saves the book to `path`, whatever this book's [`writable`](Self::writable)
    /// says: the rules are [`Book::save`]'s, this one only writes.
    ///
    /// The book is serialized before the disk is touched, so a book that
    /// cannot be written leaves nothing behind; the parent directory is
    /// created on the way, and a write that fails takes its temporary file
    /// along.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let bytes = self.bytes()?;
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let tmp = beside(path, &format!(".{}.tmp", std::process::id()));
        write_then_rename(&tmp, path, &bytes)
    }

    /// The book as the bytes of its file. A path that is not UTF-8 cannot be
    /// written as JSON, and that is reported here rather than half way through
    /// a write.
    fn bytes(&self) -> io::Result<Vec<u8>> {
        let file = SavedBook {
            schema_version: SCHEMA_VERSION,
            source_roots: &self.source_roots,
            groups: &self.groups,
            repositories: self.entries.iter().map(FileEntry::from).collect(),
        };
        serde_json::to_vec_pretty(&file).map_err(|error| io::Error::other(error.to_string()))
    }

    /// The same content, read from `path` and writable — or not.
    fn kept_at(mut self, path: Option<PathBuf>, writable: bool) -> Self {
        self.path = path;
        self.writable = writable;
        self
    }
}

/// What became of the bytes of a book file.
enum Parsed {
    /// A book, and the number of repository entries that had to be dropped.
    Book(Book, usize),
    /// Not a book this app can make sense of; the text says what it found.
    Corrupt(String),
    /// A book written with this `schema_version`, above [`SCHEMA_VERSION`].
    TooNew(u32),
}

/// Parses the bytes of a book file. The version decides first — a file from a
/// newer app may look like anything and still has to be left alone — then the
/// group tree as a whole, then each repository entry on its own, so one bad
/// entry costs only itself.
fn parse(bytes: &[u8]) -> Parsed {
    let value: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(error) => return Parsed::Corrupt(error.to_string()),
    };
    let version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .map_or(0, |version| u32::try_from(version).unwrap_or(u32::MAX));
    if version > SCHEMA_VERSION {
        return Parsed::TooNew(version);
    }
    let file: FileBook = match serde_json::from_value(value) {
        Ok(file) => file,
        Err(error) => return Parsed::Corrupt(error.to_string()),
    };
    // Version 0 is what a file without the field, or with one that is not a
    // whole number, reads as; all mean the file never was a book.
    if version == 0 {
        return Parsed::Corrupt("schema_version is missing or not a positive number".to_owned());
    }
    if !group_names_are_valid(&file.groups) {
        return Parsed::Corrupt("a group has a blank name".to_owned());
    }
    let FileBook {
        source_roots,
        groups,
        repositories,
        ..
    } = file;
    let paths = group_paths(&groups);
    let mut entries: Vec<Entry> = Vec::new();
    let mut skipped = 0;
    for value in repositories {
        // The entry has to be a well-shaped object of its own.
        let Ok(entry) = serde_json::from_value::<FileEntry>(value) else {
            skipped += 1;
            continue;
        };
        // …with a path, and one no earlier entry took.
        if entry.path.as_os_str().is_empty() || entries.iter().any(|kept| kept.path == entry.path) {
            skipped += 1;
            continue;
        }
        entries.push(Entry {
            path: entry.path,
            alias: clean_alias(entry.alias),
            // A group the file does not have loses the entry nothing but the
            // group: it stays, at the top level, where the user can find it.
            group: if paths.contains(&entry.group) {
                entry.group
            } else {
                Vec::new()
            },
            added_at: entry.added_at,
            last_opened_at: entry.last_opened_at,
            open_count: entry.open_count,
        });
    }
    let mut book = Book {
        groups,
        ..Book::default()
    };
    for root in source_roots {
        book.add_source_root(root);
    }
    book.entries = entries;
    Parsed::Book(book, skipped)
}

/// The file as it is read, without its `schema_version`, which [`parse`] reads
/// first. `repositories` stay unvalidated JSON, so one entry that does not
/// parse is one entry dropped instead of the whole book.
#[derive(Deserialize)]
struct FileBook {
    #[serde(default)]
    source_roots: Vec<PathBuf>,
    #[serde(default)]
    groups: Vec<Group>,
    #[serde(default)]
    repositories: Vec<serde_json::Value>,
}

/// The file as it is written.
#[derive(Serialize)]
struct SavedBook<'a> {
    schema_version: u32,
    source_roots: &'a [PathBuf],
    groups: &'a [Group],
    repositories: Vec<FileEntry>,
}

/// One repository in the file; every key but `path` may be missing.
#[derive(Serialize, Deserialize)]
struct FileEntry {
    path: PathBuf,
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    group: Vec<String>,
    #[serde(default)]
    added_at: Option<u64>,
    #[serde(default)]
    last_opened_at: Option<u64>,
    #[serde(default)]
    open_count: u32,
}

impl From<&Entry> for FileEntry {
    fn from(entry: &Entry) -> Self {
        Self {
            path: entry.path.clone(),
            alias: entry.alias.clone(),
            group: entry.group.clone(),
            added_at: entry.added_at,
            last_opened_at: entry.last_opened_at,
            open_count: entry.open_count,
        }
    }
}

/// A group path as the book stores and compares it: every name trimmed, or
/// `None` when any name is blank — no group can be called that.
fn normalized(path: &[String]) -> Option<Vec<String>> {
    let names: Vec<String> = path.iter().map(|name| name.trim().to_owned()).collect();
    names.iter().all(|name| !name.is_empty()).then_some(names)
}

/// An alias as it is stored: trimmed, and `None` when nothing is left.
fn clean_alias(alias: Option<String>) -> Option<String> {
    alias
        .map(|alias| alias.trim().to_owned())
        .filter(|alias| !alias.is_empty())
}

/// The group at `path` in a forest; the empty path addresses no group.
fn group_at<'a>(groups: &'a [Group], path: &[String]) -> Option<&'a Group> {
    let (name, rest) = path.split_first()?;
    groups.iter().find(|group| group.name == *name)?.at(rest)
}

/// Builds the group at `path` with the ancestors it needs. `path` is not
/// empty and no part of it is blank.
fn create_group_in(groups: &mut Vec<Group>, path: &[String]) {
    let Some((name, rest)) = path.split_first() else {
        return;
    };
    if let Some(existing) = groups.iter_mut().find(|group| group.name == *name) {
        create_group_in(&mut existing.children, rest);
        return;
    }
    let mut created = Group {
        name: name.clone(),
        children: Vec::new(),
    };
    create_group_in(&mut created.children, rest);
    groups.push(created);
}

/// Renames the group at `path` to `new_name`; `false` when there is no such
/// group or a sibling already has the name.
fn rename_group_in(groups: &mut [Group], path: &[String], new_name: &str) -> bool {
    let Some((name, rest)) = path.split_first() else {
        return false;
    };
    let Some(index) = groups.iter().position(|group| group.name == *name) else {
        return false;
    };
    if !rest.is_empty() {
        return rename_group_in(&mut groups[index].children, rest, new_name);
    }
    // The group itself is not its own competitor.
    if groups
        .iter()
        .enumerate()
        .any(|(other, group)| other != index && group.name == new_name)
    {
        return false;
    }
    groups[index].name = new_name.to_owned();
    true
}

/// Removes the group at `path` and lifts its subgroups into the list it
/// leaves; `None` when there is no such group.
fn remove_group_in(groups: &mut Vec<Group>, path: &[String]) -> Option<()> {
    let (name, rest) = path.split_first()?;
    let index = groups.iter().position(|group| group.name == *name)?;
    if !rest.is_empty() {
        return remove_group_in(&mut groups[index].children, rest);
    }
    let removed = groups.remove(index);
    merge_groups(groups, removed.children);
    Some(())
}

/// Folds `incoming` into `existing`: a group whose name is already there gives
/// its children to that one instead of becoming a second group on the same
/// path. The rest are appended, in the order they came.
fn merge_groups(existing: &mut Vec<Group>, incoming: Vec<Group>) {
    for group in incoming {
        match existing.iter_mut().find(|other| other.name == group.name) {
            Some(same) => merge_groups(&mut same.children, group.children),
            None => existing.push(group),
        }
    }
}

/// Whether every group in the forest has a name: one blank name means the
/// whole tree is malformed, which is a file this app cannot read back.
fn group_names_are_valid(groups: &[Group]) -> bool {
    groups
        .iter()
        .all(|group| !group.name.trim().is_empty() && group_names_are_valid(&group.children))
}

/// Every path of names that addresses a group in the forest.
fn group_paths(groups: &[Group]) -> Vec<Vec<String>> {
    let mut paths = Vec::new();
    collect_group_paths(groups, &[], &mut paths);
    paths
}

/// [`group_paths` below `prefix`, walking the forest.
fn collect_group_paths(groups: &[Group], prefix: &[String], out: &mut Vec<Vec<String>>) {
    for group in groups {
        let mut path = prefix.to_vec();
        path.push(group.name.clone());
        collect_group_paths(&group.children, &path, out);
        out.push(path);
    }
}

/// The book's file under the user data directory `base`.
fn book_in(base: &Path) -> PathBuf {
    base.join("pitui").join(BOOK_FILE_NAME)
}

/// `path` with `suffix` appended to its file name: where the temporary file
/// of a save and the copy of a corrupt book go, next to the book itself.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Copies `bytes` next to `path` as `<file>.corrupt`, then `.corrupt.1`,
/// `.corrupt.2`, … — whichever is free, never over an earlier copy. `None`
/// when no copy could be made; the original file is still there in that case,
/// and it is only replaced if the user then saves.
fn copy_aside(path: &Path, bytes: &[u8]) -> Option<PathBuf> {
    (0..1000_u32)
        .map(|attempt| match attempt {
            0 => beside(path, ".corrupt"),
            attempt => beside(path, &format!(".corrupt.{attempt}")),
        })
        .find_map(|copy| write_new(&copy, bytes))
}

/// Writes `bytes` to a file that must not exist yet. `None` when the name is
/// taken or the write fails, and a file that was only half written goes away.
fn write_new(path: &Path, bytes: &[u8]) -> Option<PathBuf> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .ok()?;
    match file.write_all(bytes).and_then(|()| file.flush()) {
        Ok(()) => Some(path.to_path_buf()),
        Err(_) => {
            let _ = fs::remove_file(path);
            None
        }
    }
}

/// Writes `bytes` to `tmp`, flushed to the file, then renames it over
/// `target`. Whatever fails takes the temporary file along. The same dance as
/// `drafts.rs`, kept here too: a draft and a book are different files, and
/// neither module should own the other's directory.
fn write_then_rename(tmp: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = (|| -> io::Result<()> {
        let mut writer = BufWriter::new(fs::File::create(tmp)?);
        writer.write_all(bytes)?;
        writer.flush()
    })();
    let renamed = written.and_then(|()| fs::rename(tmp, target));
    if let Err(error) = renamed {
        let _ = fs::remove_file(tmp);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A group path as the UI would hand one over.
    fn group_path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    /// An entry as a hand-written file would hold it: no alias, no group, and
    /// a count only when it was ever opened.
    fn entry(path: &str, last_opened_at: Option<u64>) -> Entry {
        Entry {
            path: PathBuf::from(path),
            alias: None,
            group: Vec::new(),
            added_at: Some(1),
            last_opened_at,
            open_count: if last_opened_at.is_some() { 1 } else { 0 },
        }
    }

    /// The paths of `entries`, in the order they come in.
    fn paths_of<'a>(entries: &[&'a Entry]) -> Vec<&'a Path> {
        entries.iter().map(|entry| entry.path()).collect()
    }

    /// The file names in `dir`, sorted, so a listing can be asserted on.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn opening_a_new_repository_adds_it_with_a_count_of_one() {
        let mut book = Book::default();
        book.open("/repo/kit", 1_700_000_000);
        assert_eq!(book.len(), 1);
        let entry = book.get(Path::new("/repo/kit")).unwrap();
        assert_eq!(entry.alias(), None);
        assert_eq!(entry.group(), &[] as &[String]);
        assert_eq!(entry.added_at(), Some(1_700_000_000));
        assert_eq!(entry.last_opened_at(), Some(1_700_000_000));
        assert_eq!(entry.open_count(), 1);
    }

    #[test]
    fn opening_again_bumps_the_count_and_the_time_and_keeps_the_rest() {
        let mut book = Book::default();
        book.open("/repo/kit", 100);
        book.open("/repo/other", 150);
        book.open("/repo/kit", 200);
        book.open("/repo/kit", 300);
        assert_eq!(book.len(), 2);
        let entry = book.get(Path::new("/repo/kit")).unwrap();
        assert_eq!(entry.added_at(), Some(100));
        assert_eq!(entry.last_opened_at(), Some(300));
        assert_eq!(entry.open_count(), 3);
        // Bumping an entry does not move it to the end of the book.
        assert_eq!(
            paths_of(&book.filter("")),
            [Path::new("/repo/kit"), Path::new("/repo/other")]
        );
    }

    #[test]
    fn a_trailing_separator_is_the_same_repository() {
        let mut book = Book::default();
        book.open("/repo/kit", 1);
        book.open("/repo/kit/", 2);
        assert_eq!(book.len(), 1);
        assert_eq!(book.get(Path::new("/repo/kit/")).unwrap().open_count(), 2);
        assert_eq!(book.get(Path::new("/repo/kit")).unwrap().open_count(), 2);
        assert_eq!(book.get(Path::new("/repo/other")), None);
    }

    #[test]
    fn adding_a_repository_records_it_without_opening_it() {
        let mut book = Book::default();
        book.open("/repo/opened", 100);
        assert!(book.add("/repo/found", 200));
        assert_eq!(book.len(), 2);
        let entry = book.get(Path::new("/repo/found")).unwrap();
        assert_eq!(entry.added_at(), Some(200));
        assert_eq!(entry.last_opened_at(), None);
        assert_eq!(entry.open_count(), 0);
        // A path the book already holds is not added twice, and the entry it
        // already has keeps its count.
        assert!(!book.add("/repo/found", 300));
        assert!(!book.add("/repo/opened", 300));
        assert_eq!(book.len(), 2);
        assert_eq!(book.get(Path::new("/repo/opened")).unwrap().open_count(), 1);
        // Never opened, so it is not ahead of anything that was.
        assert_eq!(
            paths_of(&book.recent(5)),
            [Path::new("/repo/opened"), Path::new("/repo/found")]
        );
        // Opening it later makes it an ordinary entry that keeps `added_at`.
        book.open("/repo/found", 400);
        assert_eq!(book.get(Path::new("/repo/found")).unwrap().open_count(), 1);
        assert_eq!(
            book.get(Path::new("/repo/found")).unwrap().added_at(),
            Some(200)
        );
    }

    #[test]
    fn removing_a_repository_leaves_its_directory_on_disk() {
        let repo = tempfile::tempdir().unwrap();
        let path = repo.path();
        std::fs::write(path.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let mut book = Book::default();
        book.open(path, 10);
        assert!(book.remove(path));
        assert!(book.is_empty());
        assert!(!book.remove(path));
        // Forgetting a repository is not deleting it.
        assert!(path.join("HEAD").is_file());
    }

    #[test]
    fn relocating_keeps_everything_about_the_entry_but_its_path() {
        let mut book = Book::default();
        book.open("/repo/one", 100);
        book.open("/repo/two", 300);
        book.create_group(&["Work".to_owned(), "Clients".to_owned()]);
        assert!(book.move_to_group(
            Path::new("/repo/one"),
            Some(vec!["Work".into(), "Clients".into()])
        ));
        assert!(book.set_alias(Path::new("/repo/one"), Some("one".to_owned())));
        assert!(book.relocate(Path::new("/repo/one"), "/elsewhere/one".into()));
        let entry = book.get(Path::new("/elsewhere/one")).unwrap();
        assert_eq!(entry.alias(), Some("one"));
        assert_eq!(entry.group(), ["Work", "Clients"]);
        assert_eq!(entry.added_at(), Some(100));
        assert_eq!(entry.last_opened_at(), Some(100));
        assert_eq!(entry.open_count(), 1);
        assert_eq!(book.len(), 2);
        assert_eq!(
            paths_of(&book.entries.iter().collect::<Vec<_>>()),
            [Path::new("/elsewhere/one"), Path::new("/repo/two")]
        );
        assert!(book.get(Path::new("/repo/one")).is_none());
        // Relocating onto a path the book already holds, or from one it does
        // not, changes nothing.
        assert!(!book.relocate(Path::new("/elsewhere/one"), "/repo/two".into()));
        assert!(!book.relocate(Path::new("/repo/one"), "/repo/three".into()));
        assert_eq!(book.len(), 2);
        assert!(book.get(Path::new("/elsewhere/one")).is_some());
    }

    #[test]
    fn an_alias_is_trimmed_and_a_blank_one_is_none() {
        let mut book = Book::default();
        book.open("/repo/kit", 1);
        assert!(book.set_alias(Path::new("/repo/kit"), Some("  kit \n".to_owned())));
        assert_eq!(
            book.get(Path::new("/repo/kit")).unwrap().alias(),
            Some("kit")
        );
        assert!(book.set_alias(Path::new("/repo/kit"), Some(" \t ".to_owned())));
        assert_eq!(book.get(Path::new("/repo/kit")).unwrap().alias(), None);
        assert!(book.set_alias(Path::new("/repo/kit"), None));
        assert_eq!(book.get(Path::new("/repo/kit")).unwrap().alias(), None);
        // An entry the book does not hold gets no alias.
        assert!(!book.set_alias(Path::new("/repo/other"), Some("no".to_owned())));
    }

    #[test]
    fn recent_puts_the_newest_first_and_the_never_opened_last() {
        let mut book = Book::default();
        book.open("/repo/one", 100);
        book.open("/repo/two", 300);
        book.open("/repo/three", 200);
        book.entries.push(entry("/repo/four", None));
        book.entries.push(entry("/repo/five", None));
        assert_eq!(
            paths_of(&book.recent(10)),
            [
                Path::new("/repo/two"),
                Path::new("/repo/three"),
                Path::new("/repo/one"),
                Path::new("/repo/four"),
                Path::new("/repo/five"),
            ]
        );
    }

    #[test]
    fn recent_honours_the_limit() {
        let mut book = Book::default();
        book.open("/repo/one", 100);
        book.open("/repo/two", 200);
        assert!(book.recent(0).is_empty());
        assert_eq!(paths_of(&book.recent(1)), [Path::new("/repo/two")]);
        assert_eq!(book.recent(100).len(), 2);
        assert_eq!(book.recent(2).len(), 2);
    }

    #[test]
    fn recent_keeps_the_book_order_among_entries_opened_at_the_same_second() {
        let mut book = Book::default();
        book.open("/repo/one", 500);
        book.open("/repo/two", 500);
        book.open("/repo/three", 500);
        assert_eq!(
            paths_of(&book.recent(3)),
            [
                Path::new("/repo/one"),
                Path::new("/repo/two"),
                Path::new("/repo/three"),
            ]
        );
    }

    #[test]
    fn filter_matches_an_alias_a_path_and_a_group_path() {
        let mut book = Book::default();
        book.open("/Users/me/src/kit", 1);
        book.open("/Users/me/src/app", 2);
        book.open("/opt/tools/bin", 3);
        book.set_alias(Path::new("/Users/me/src/app"), Some("Launcher".to_owned()));
        book.create_group(&group_path(&["Team", "Core"]));
        assert!(book.move_to_group(
            Path::new("/opt/tools/bin"),
            Some(group_path(&["Team", "Core"]))
        ));
        assert_eq!(
            paths_of(&book.filter("kit")),
            [Path::new("/Users/me/src/kit")]
        );
        assert_eq!(
            paths_of(&book.filter("launcher")),
            [Path::new("/Users/me/src/app")]
        );
        assert_eq!(
            paths_of(&book.filter("src")),
            [
                Path::new("/Users/me/src/kit"),
                Path::new("/Users/me/src/app")
            ]
        );
        assert_eq!(
            paths_of(&book.filter("Team/Core")),
            [Path::new("/opt/tools/bin")]
        );
        assert_eq!(
            paths_of(&book.filter("core")),
            [Path::new("/opt/tools/bin")]
        );
        assert!(book.filter("nothing").is_empty());
    }

    #[test]
    fn filter_ignores_case_even_outside_ascii() {
        let mut book = Book::default();
        book.open("/repo/kit", 1);
        book.open("/repo/üst", 2);
        assert_eq!(paths_of(&book.filter("KIT")), [Path::new("/repo/kit")]);
        assert_eq!(paths_of(&book.filter("ÜST")), [Path::new("/repo/üst")]);
        assert_eq!(book.filter("KİT").len(), 0);
    }

    #[test]
    fn an_empty_filter_returns_every_entry_in_book_order() {
        let mut book = Book::default();
        book.open("/repo/one", 1);
        book.open("/repo/two", 2);
        assert_eq!(book.filter("").len(), 2);
        assert_eq!(
            paths_of(&book.filter(" \t\n")),
            [Path::new("/repo/one"), Path::new("/repo/two")]
        );
    }

    #[test]
    fn entries_in_lists_the_entries_directly_in_a_group() {
        let mut book = Book::default();
        book.open("/repo/one", 1);
        book.open("/repo/two", 2);
        book.open("/repo/three", 3);
        book.open("/repo/four", 4);
        book.create_group(&group_path(&["Team"]));
        book.create_group(&group_path(&["Team", "Core"]));
        assert!(book.move_to_group(Path::new("/repo/two"), Some(group_path(&["Team"]))));
        assert!(book.move_to_group(
            Path::new("/repo/three"),
            Some(group_path(&["Team", "Core"]))
        ));
        assert_eq!(
            paths_of(&book.entries_in(Some(&group_path(&["Team"])))),
            [Path::new("/repo/two")]
        );
        assert_eq!(
            paths_of(&book.entries_in(Some(&group_path(&["Team", "Core"])))),
            [Path::new("/repo/three")]
        );
        // `None` is the entries in no group at all.
        assert_eq!(
            paths_of(&book.entries_in(None)),
            [Path::new("/repo/one"), Path::new("/repo/four")]
        );
        assert!(book.entries_in(Some(&group_path(&["Nope"]))).is_empty());
        assert!(book.entries_in(Some(&group_path(&[" "]))).is_empty());
    }

    #[test]
    fn create_group_builds_the_missing_ancestors() {
        let mut book = Book::default();
        assert!(book.create_group(&group_path(&["Team", "Core"])));
        assert!(book.group_exists(&group_path(&["Team"])));
        assert!(book.group_exists(&group_path(&["Team", "Core"])));
        assert!(!book.group_exists(&group_path(&["Core"])));
        assert_eq!(book.groups().len(), 1);
        assert_eq!(book.groups()[0].name(), "Team");
        assert_eq!(book.groups()[0].children().len(), 1);
        assert_eq!(book.groups()[0].children()[0].name(), "Core");
        assert!(book.groups()[0].children()[0].children().is_empty());
    }

    #[test]
    fn create_group_refuses_what_is_already_there_and_what_has_no_name() {
        let mut book = Book::default();
        book.create_group(&group_path(&["Team"]));
        assert!(!book.create_group(&group_path(&["Team"])));
        assert!(!book.create_group(&group_path(&["Team", " "])));
        // A blank name along the way creates nothing at all.
        assert!(!book.create_group(&group_path(&["Fresh", " "])));
        assert!(!book.group_exists(&group_path(&["Fresh"])));
        // The top level always exists and cannot be made.
        assert!(!book.create_group(&[]));
        assert_eq!(book.groups().len(), 1);
        // Names are trimmed, so a padded path is the same group.
        assert!(!book.create_group(&group_path(&["  Team  "])));
        assert!(book.group_exists(&group_path(&[" Team "])));
    }

    #[test]
    fn rename_group_takes_the_entries_along() {
        let mut book = Book::default();
        book.open("/repo/one", 1);
        book.open("/repo/two", 2);
        book.create_group(&group_path(&["Team", "Core"]));
        assert!(book.move_to_group(Path::new("/repo/one"), Some(group_path(&["Team"]))));
        assert!(book.move_to_group(Path::new("/repo/two"), Some(group_path(&["Team", "Core"]))));
        assert!(book.rename_group(&group_path(&["Team"]), "Dev"));
        assert!(book.group_exists(&group_path(&["Dev"])));
        assert!(book.group_exists(&group_path(&["Dev", "Core"])));
        assert!(!book.group_exists(&group_path(&["Team"])));
        assert_eq!(
            book.get(Path::new("/repo/one")).unwrap().group(),
            ["Dev"].as_slice()
        );
        assert_eq!(
            book.get(Path::new("/repo/two")).unwrap().group(),
            ["Dev", "Core"].as_slice()
        );
        // Renaming a subgroup only touches what is under it.
        assert!(book.rename_group(&group_path(&["Dev", "Core"]), "Kernel"));
        assert_eq!(
            book.get(Path::new("/repo/two")).unwrap().group(),
            ["Dev", "Kernel"].as_slice()
        );
    }

    #[test]
    fn rename_group_refuses_a_blank_name_a_duplicate_sibling_and_a_missing_group() {
        let mut book = Book::default();
        book.create_group(&group_path(&["Team"]));
        book.create_group(&group_path(&["Dev"]));
        assert!(!book.rename_group(&group_path(&["Team"]), "Dev"));
        assert!(!book.rename_group(&group_path(&["Team"]), "  "));
        assert!(!book.rename_group(&group_path(&["Nope"]), "Other"));
        assert!(book.rename_group(&group_path(&["Team"]), "Team"));
        // The names are still there, and still one group per path.
        assert_eq!(book.groups().len(), 2);
        assert!(book.group_exists(&group_path(&["Team"])));
        assert!(book.group_exists(&group_path(&["Dev"])));
    }

    #[test]
    fn delete_group_moves_the_entries_to_the_parent_and_lifts_the_subgroups() {
        let mut book = Book::default();
        book.open("/repo/one", 1);
        book.open("/repo/two", 2);
        book.open("/repo/three", 3);
        book.create_group(&group_path(&["Team", "Core", "Deep"]));
        book.move_to_group(Path::new("/repo/one"), Some(group_path(&["Team"])));
        book.move_to_group(Path::new("/repo/two"), Some(group_path(&["Team", "Core"])));
        book.move_to_group(
            Path::new("/repo/three"),
            Some(group_path(&["Team", "Core", "Deep"])),
        );
        // Two entries were in the group that goes away; the third one is in a
        // subgroup, which keeps its own entries and only loses a level.
        assert_eq!(book.delete_group(&group_path(&["Team", "Core"])), 1);
        assert!(!book.group_exists(&group_path(&["Team", "Core"])));
        assert!(book.group_exists(&group_path(&["Team", "Deep"])));
        assert_eq!(
            book.get(Path::new("/repo/one")).unwrap().group(),
            ["Team"].as_slice()
        );
        assert_eq!(
            book.get(Path::new("/repo/two")).unwrap().group(),
            ["Team"].as_slice()
        );
        assert_eq!(
            book.get(Path::new("/repo/three")).unwrap().group(),
            ["Team", "Deep"].as_slice()
        );
        // Nothing was lost on the way.
        assert_eq!(book.len(), 3);
    }

    #[test]
    fn deleting_a_top_level_group_ungroups_its_entries() {
        let mut book = Book::default();
        book.open("/repo/one", 1);
        book.open("/repo/two", 2);
        book.create_group(&group_path(&["Team"]));
        book.create_group(&group_path(&["Team", "Core"]));
        book.move_to_group(Path::new("/repo/one"), Some(group_path(&["Team"])));
        book.move_to_group(Path::new("/repo/two"), Some(group_path(&["Team", "Core"])));
        assert_eq!(book.delete_group(&group_path(&["Team"])), 1);
        // "Team" is gone, and the subgroup it held is a top-level group now.
        assert_eq!(book.groups().len(), 1);
        assert_eq!(book.groups()[0].name(), "Core");
        assert!(book.group_exists(&group_path(&["Core"])));
        assert_eq!(
            book.get(Path::new("/repo/one")).unwrap().group(),
            &[] as &[String]
        );
        assert_eq!(
            book.get(Path::new("/repo/two")).unwrap().group(),
            ["Core"].as_slice()
        );
        assert_eq!(book.len(), 2);
    }

    #[test]
    fn deleting_a_group_merges_a_lifted_subgroup_into_its_new_sibling() {
        let mut book = Book::default();
        book.create_group(&group_path(&["Team", "Core"]));
        book.create_group(&group_path(&["Core"]));
        // "Team" goes away, so its "Core" has to join the top-level "Core".
        assert_eq!(book.delete_group(&group_path(&["Team"])), 0);
        assert_eq!(book.groups().len(), 1);
        assert_eq!(book.groups()[0].name(), "Core");
        assert!(book.group_exists(&group_path(&["Core"])));
    }

    #[test]
    fn deleting_a_missing_group_moves_nothing() {
        let mut book = Book::default();
        book.open("/repo/one", 1);
        book.create_group(&group_path(&["Team"]));
        assert_eq!(book.delete_group(&group_path(&["Nope"])), 0);
        assert_eq!(book.delete_group(&[]), 0);
        assert_eq!(book.groups().len(), 1);
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn move_to_group_refuses_a_missing_entry_or_group() {
        let mut book = Book::default();
        book.open("/repo/one", 1);
        book.create_group(&group_path(&["Team"]));
        assert!(!book.move_to_group(Path::new("/repo/nope"), Some(group_path(&["Team"]))));
        assert!(!book.move_to_group(Path::new("/repo/one"), Some(group_path(&["Nope"]))));
        assert!(!book.move_to_group(Path::new("/repo/one"), Some(group_path(&[" "]))));
        assert!(book.move_to_group(Path::new("/repo/one"), Some(group_path(&["Team"]))));
        // And back out of every group.
        assert!(book.move_to_group(Path::new("/repo/one"), None));
        assert_eq!(
            book.get(Path::new("/repo/one")).unwrap().group(),
            &[] as &[String]
        );
    }

    #[test]
    fn source_roots_keep_their_order_and_ignore_duplicates() {
        let mut book = Book::default();
        assert!(book.add_source_root("/Users/me/src"));
        assert!(book.add_source_root("/opt/work"));
        assert!(!book.add_source_root("/Users/me/src"));
        assert_eq!(
            book.source_roots(),
            [Path::new("/Users/me/src"), Path::new("/opt/work")]
        );
        assert!(book.remove_source_root(Path::new("/Users/me/src")));
        assert!(!book.remove_source_root(Path::new("/Users/me/src")));
        assert_eq!(book.source_roots(), [Path::new("/opt/work")]);
        // A trailing separator is the same directory.
        assert!(!book.add_source_root("/opt/work/"));
        assert!(book.remove_source_root(Path::new("/opt/work/")));
        assert!(book.source_roots().is_empty());
    }

    #[test]
    fn a_missing_file_is_an_empty_writable_book() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pitui").join("repositories.json");
        let outcome = load_from(&path);
        assert_eq!(outcome.status, LoadStatus::Missing);
        assert!(outcome.book.is_empty());
        assert_eq!(outcome.path, Some(path.clone()));
        assert!(outcome.book.writable());
        assert_eq!(outcome.book.path(), Some(path.as_path()));
        // Saving creates the directory that was not there, and only the file.
        outcome.book.save().unwrap();
        assert_eq!(names_in(dir.path()), ["pitui"]);
        assert_eq!(names_in(&dir.path().join("pitui")), ["repositories.json"]);
        assert_eq!(load_from(&path).status, LoadStatus::Loaded);
    }

    #[test]
    fn without_a_data_directory_the_book_is_read_only() {
        let outcome = open_from(None);
        assert_eq!(outcome.status, LoadStatus::NoDataDir);
        assert!(outcome.book.is_empty());
        assert_eq!(outcome.path, None);
        assert!(!outcome.book.writable());
        assert_eq!(outcome.book.path(), None);
        let error = outcome.book.save().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "the book is read-only");
    }

    #[test]
    fn with_a_data_directory_the_book_lives_under_pitui() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = open_from(Some(dir.path().to_path_buf()));
        assert_eq!(outcome.status, LoadStatus::Missing);
        assert_eq!(
            outcome.path,
            Some(dir.path().join("pitui").join("repositories.json"))
        );
        outcome.book.save().unwrap();
        assert!(dir.path().join("pitui").join("repositories.json").is_file());
    }

    #[test]
    fn the_book_path_is_the_data_dir_under_pitui() {
        let base = Path::new("/Users/me/Library/Application Support");
        assert_eq!(
            book_in(base),
            PathBuf::from("/Users/me/Library/Application Support/pitui/repositories.json")
        );
    }

    #[test]
    fn a_book_round_trips_through_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let mut book = Book::default();
        book.add_source_root("/Users/me/src");
        book.add_source_root("/opt/work");
        book.create_group(&group_path(&["Team"]));
        book.create_group(&group_path(&["Team", "Core"]));
        book.open("/Users/me/src/kit", 1_700_000_000);
        book.open("/opt/work/app", 1_700_000_500);
        book.open("/opt/work/app", 1_700_000_600);
        book.set_alias(Path::new("/Users/me/src/kit"), Some("kit".to_owned()));
        assert!(book.move_to_group(
            Path::new("/opt/work/app"),
            Some(group_path(&["Team", "Core"]))
        ));
        book.entries.push(entry("/Users/me/src/never", None));
        book.save_to(&path).unwrap();

        let outcome = load_from(&path);
        assert_eq!(outcome.status, LoadStatus::Loaded);
        // Content equality: the book that came back is the one that went in,
        // even though only one of the two knows about a file.
        assert_eq!(outcome.book, book);
        assert!(outcome.book.writable());
        assert_eq!(outcome.path, Some(path.clone()));
        // What came back is what went in, entry by entry.
        assert_eq!(
            outcome
                .book
                .get(Path::new("/opt/work/app"))
                .unwrap()
                .open_count(),
            2
        );
        assert_eq!(
            outcome
                .book
                .get(Path::new("/Users/me/src/never"))
                .unwrap()
                .open_count(),
            0
        );
        assert_eq!(
            outcome
                .book
                .get(Path::new("/Users/me/src/never"))
                .unwrap()
                .last_opened_at(),
            None
        );
    }

    #[test]
    fn the_file_has_the_documented_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let mut book = Book::default();
        book.add_source_root("/Users/me/src");
        book.create_group(&group_path(&["Team", "Core"]));
        book.open("/Users/me/src/kit", 1_700_000_000);
        book.open("/Users/me/src/kit", 1_700_000_400);
        book.open("/Users/me/src/kit", 1_700_000_500);
        book.set_alias(Path::new("/Users/me/src/kit"), Some("kit".to_owned()));
        assert!(book.move_to_group(
            Path::new("/Users/me/src/kit"),
            Some(group_path(&["Team", "Core"]))
        ));
        book.save_to(&path).unwrap();

        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["schema_version"], SCHEMA_VERSION);
        assert_eq!(value["source_roots"], serde_json::json!(["/Users/me/src"]));
        assert_eq!(value["groups"][0]["name"], "Team");
        assert_eq!(value["groups"][0]["children"][0]["name"], "Core");
        assert_eq!(
            value["groups"][0]["children"][0]["children"],
            serde_json::json!([])
        );
        let repository = &value["repositories"][0];
        assert_eq!(repository["path"], "/Users/me/src/kit");
        assert_eq!(repository["alias"], "kit");
        assert_eq!(repository["group"], serde_json::json!(["Team", "Core"]));
        assert_eq!(repository["added_at"], 1_700_000_000_u64);
        assert_eq!(repository["last_opened_at"], 1_700_000_500_u64);
        assert_eq!(repository["open_count"], 3);
    }

    #[test]
    fn a_file_with_only_a_version_loads_an_empty_book() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(&path, r#"{"schema_version": 1}"#).unwrap();
        let outcome = load_from(&path);
        assert_eq!(outcome.status, LoadStatus::Loaded);
        assert_eq!(outcome.book, Book::default());
    }

    #[test]
    fn a_corrupt_file_is_copied_aside_before_the_book_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let original: &[u8] = b"{ this is not a book";
        std::fs::write(&path, original).unwrap();

        let outcome = load_from(&path);
        let LoadStatus::Corrupt { reason, kept } = outcome.status else {
            panic!("expected a corrupt file, got {:?}", outcome.status);
        };
        let kept = kept.unwrap();
        assert_eq!(kept, dir.path().join("repositories.json.corrupt"));
        assert_eq!(std::fs::read(&kept).unwrap(), original);
        assert!(outcome.book.is_empty());
        assert!(outcome.book.writable());
        // The reason keeps the parse error, so the user can look for themselves.
        assert!(!reason.is_empty(), "a corrupt file needs a reason");

        // The book is writable, and saving puts a real book where the junk was.
        outcome.book.save().unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("\"schema_version\": 1")
        );
        assert_eq!(load_from(&path).status, LoadStatus::Loaded);
        // The copy is still there, next to the new book.
        assert_eq!(std::fs::read(&kept).unwrap(), original);
    }

    #[test]
    fn corrupt_copies_are_numbered_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(
            dir.path().join("repositories.json.corrupt"),
            "an earlier copy",
        )
        .unwrap();
        std::fs::write(&path, "still not a book").unwrap();

        let first = load_from(&path);
        let LoadStatus::Corrupt {
            kept: Some(kept), ..
        } = first.status
        else {
            panic!("expected a corrupt file, got {:?}", first.status);
        };
        assert_eq!(kept, dir.path().join("repositories.json.corrupt.1"));
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "still not a book");

        std::fs::write(&path, "and again").unwrap();
        let second = load_from(&path);
        let LoadStatus::Corrupt {
            kept: Some(kept), ..
        } = second.status
        else {
            panic!("expected a corrupt file, got {:?}", second.status);
        };
        assert_eq!(kept, dir.path().join("repositories.json.corrupt.2"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("repositories.json.corrupt")).unwrap(),
            "an earlier copy"
        );
    }

    #[test]
    fn a_book_from_a_newer_app_is_read_only_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let original: &[u8] =
            br#"{"schema_version": 2, "repositories": [{"path": "/repo", "future": true}]}"#;
        std::fs::write(&path, original).unwrap();

        let outcome = load_from(&path);
        assert_eq!(
            outcome.status,
            LoadStatus::TooNew {
                found: 2,
                supported: SCHEMA_VERSION
            }
        );
        assert!(outcome.book.is_empty());
        assert!(!outcome.book.writable());
        assert_eq!(outcome.path, Some(path.clone()));
        let error = outcome.book.save().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        // Nothing was written, and nothing was copied aside either.
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(names_in(dir.path()), ["repositories.json"]);
    }

    #[test]
    fn a_newer_version_wins_even_when_the_rest_does_not_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let original: &[u8] = br#"{"schema_version": 99, "groups": 7}"#;
        std::fs::write(&path, original).unwrap();
        let outcome = load_from(&path);
        assert_eq!(
            outcome.status,
            LoadStatus::TooNew {
                found: 99,
                supported: SCHEMA_VERSION
            }
        );
        assert!(!outcome.book.writable());
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn schema_version_zero_is_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(&path, r#"{"schema_version": 0, "repositories": []}"#).unwrap();
        let outcome = load_from(&path);
        assert!(matches!(
            outcome.status,
            LoadStatus::Corrupt { kept: Some(_), .. }
        ));
        assert!(outcome.book.is_empty());
        assert!(outcome.book.writable());
    }

    #[test]
    fn a_file_without_a_schema_version_is_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(&path, r#"{"repositories": [{"path": "/repo"}]}"#).unwrap();
        let outcome = load_from(&path);
        assert!(matches!(outcome.status, LoadStatus::Corrupt { .. }));
        assert!(outcome.book.is_empty());
        // A file of the wrong shape altogether, too.
        std::fs::write(&path, "[1, 2, 3]").unwrap();
        let outcome = load_from(&path);
        assert!(matches!(outcome.status, LoadStatus::Corrupt { .. }));
        std::fs::write(&path, "").unwrap();
        let outcome = load_from(&path);
        assert!(matches!(outcome.status, LoadStatus::Corrupt { .. }));
    }

    #[test]
    fn a_group_with_a_blank_name_is_a_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(
            &path,
            r#"{"schema_version": 1, "groups": [{"name": "Team", "children": [{"name": " ", "children": []}]}], "repositories": []}"#,
        )
        .unwrap();
        let outcome = load_from(&path);
        assert!(matches!(outcome.status, LoadStatus::Corrupt { .. }));
        assert!(outcome.book.is_empty());
        assert!(outcome.book.groups().is_empty());
    }

    #[test]
    fn one_invalid_entry_among_valid_ones_is_dropped_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(
            &path,
            r#"{
                "schema_version": 1,
                "repositories": [
                    {"path": "/one"},
                    {"path": ""},
                    {"alias": "no path at all"},
                    {"path": 42},
                    {"path": "/two", "open_count": 4}
                ]
            }"#,
        )
        .unwrap();
        let outcome = load_from(&path);
        assert_eq!(outcome.status, LoadStatus::Repaired { skipped: 3 });
        assert_eq!(
            paths_of(&outcome.book.filter("")),
            [Path::new("/one"), Path::new("/two")]
        );
        assert_eq!(outcome.book.get(Path::new("/two")).unwrap().open_count(), 4);
        // A repaired book is a book: it saves, and then it loads clean.
        outcome.book.save().unwrap();
        assert_eq!(load_from(&path).status, LoadStatus::Loaded);
    }

    #[test]
    fn a_duplicate_path_is_kept_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(
            &path,
            r#"{"schema_version": 1, "repositories": [{"path": "/repo", "alias": "first"}, {"path": "/repo", "alias": "second"}]}"#,
        )
        .unwrap();
        let outcome = load_from(&path);
        assert_eq!(outcome.status, LoadStatus::Repaired { skipped: 1 });
        assert_eq!(outcome.book.len(), 1);
        assert_eq!(
            outcome.book.get(Path::new("/repo")).unwrap().alias(),
            Some("first")
        );
    }

    #[test]
    fn an_entry_whose_group_does_not_exist_stays_at_the_top_level() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(
            &path,
            r#"{
                "schema_version": 1,
                "groups": [{"name": "Team", "children": []}],
                "repositories": [
                    {"path": "/one", "group": ["Team"]},
                    {"path": "/two", "group": ["Ghost"]},
                    {"path": "/three", "group": ["Team", "Ghost"]}
                ]
            }"#,
        )
        .unwrap();
        let outcome = load_from(&path);
        // Nothing was dropped: an entry keeps its place, only not its group.
        assert_eq!(outcome.status, LoadStatus::Loaded);
        assert_eq!(outcome.book.len(), 3);
        assert_eq!(
            outcome.book.get(Path::new("/one")).unwrap().group(),
            ["Team"].as_slice()
        );
        assert_eq!(
            outcome.book.get(Path::new("/two")).unwrap().group(),
            &[] as &[String]
        );
        assert_eq!(
            outcome.book.get(Path::new("/three")).unwrap().group(),
            &[] as &[String]
        );
    }

    #[test]
    fn an_alias_in_the_file_is_trimmed_and_a_blank_one_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        std::fs::write(
            &path,
            r#"{"schema_version": 1, "repositories": [{"path": "/one", "alias": "  kit  "}, {"path": "/two", "alias": "  "}]}"#,
        )
        .unwrap();
        let outcome = load_from(&path);
        assert_eq!(outcome.status, LoadStatus::Loaded);
        assert_eq!(
            outcome.book.get(Path::new("/one")).unwrap().alias(),
            Some("kit")
        );
        assert_eq!(outcome.book.get(Path::new("/two")).unwrap().alias(), None);
    }

    #[test]
    fn a_book_with_no_file_cannot_be_saved() {
        let error = Book::default().save().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("no file"), "{error}");
    }

    #[test]
    fn save_to_writes_a_book_wherever_it_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let mut book = Book::default();
        book.open("/repo/kit", 1);
        let path = dir.path().join("elsewhere").join("book.json");
        book.save_to(&path).unwrap();
        assert_eq!(load_from(&path).book, book);
        // Even a read-only one: the rules live in `save`.
        let other = Book {
            writable: false,
            ..Book::default()
        };
        assert_eq!(
            other.save().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        other.save_to(&path).unwrap();
    }

    #[test]
    fn saving_leaves_only_the_book_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let mut book = Book::default();
        book.open("/repo/kit", 1);
        for _ in 0..2 {
            book.save_to(&path).unwrap();
            assert_eq!(names_in(dir.path()), ["repositories.json"]);
        }
    }

    #[test]
    fn a_failed_save_leaves_no_temporary_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        // The target is a directory, so the rename cannot succeed.
        let target = dir.path().join("book.json");
        std::fs::create_dir(&target).unwrap();
        let mut book = Book::default();
        book.open("/repo/kit", 1);
        assert!(book.save_to(&target).is_err());
        assert_eq!(names_in(dir.path()), ["book.json"]);
        assert!(target.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_cannot_be_saved() {
        use std::os::unix::ffi::OsStringExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repositories.json");
        let mut book = Book::default();
        book.open(
            PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff])),
            1,
        );
        let error = book.save_to(&path).unwrap_err();
        assert!(error.to_string().contains("UTF-8"), "{error}");
        // Nothing was written, not even a temporary file.
        assert!(!path.exists());
        assert_eq!(names_in(dir.path()), Vec::<String>::new());
    }
}
