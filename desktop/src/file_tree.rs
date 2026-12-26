//! File column of the diff viewer: the files of a commit, a comparison or the
//! working tree, sectioned, folded, sorted and narrowed.
//!
//! The column is a flat list of rows derived from the sections, so every rule
//! that shapes it — one node per path component, the three arrangements, the
//! two orders, the filter and the folds — is plain data here and stays
//! testable without a GPUI context.

use std::{cmp::Ordering, collections::HashSet};

use pitui_core::GitPath;
use pitui_git::desktop::ChangeKind;

/// How the column arranges the files of its sections.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FileView {
    /// Every section on its own, with the directories folded into nodes.
    #[default]
    Tree,
    /// Every section on its own, as one flat list of full paths.
    List,
    /// One flat list across every section, so a path that is both staged and
    /// unstaged is listed twice.
    Combined,
}

/// Order the files are listed in.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FileSort {
    /// By full path, ignoring case.
    #[default]
    Path,
    /// By status letter, then by path.
    Status,
}

/// One file of a section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileEntry {
    pub path: GitPath,
    /// The path a rename or copy started from.
    pub old_path: Option<GitPath>,
    pub kind: ChangeKind,
}

impl FileEntry {
    /// Whether Git can blame the path as it is in `HEAD`: a change that
    /// added, renamed or deleted the path left nothing there to read.
    pub fn blamable(&self) -> bool {
        matches!(
            self.kind,
            ChangeKind::Modified | ChangeKind::TypeChanged | ChangeKind::Unmerged
        )
    }
}

/// One section of the column: a label and the files it holds, e.g. `Staged`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileGroup {
    pub label: String,
    pub entries: Vec<FileEntry>,
}

/// One row of the column, in drawing order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileRow {
    /// Opens a section, also when the filter leaves it nothing to show, so the
    /// section stays visible as an empty one. The combined view has no
    /// sections and therefore never draws a header.
    Header {
        /// Index into [`FileTree::groups`].
        group: usize,
    },
    /// A directory node; `depth` is `0` at the top level.
    Directory {
        /// Full path ending in `/`, e.g. `"src/git/"`, which is also the key
        /// the fold state keeps.
        path: String,
        depth: usize,
        /// Whether the rows below it follow.
        expanded: bool,
        /// Files below the directory that the filter kept, counted while it is
        /// folded and hides them.
        files: usize,
    },
    /// A file row; `depth` is `0` outside the tree view.
    File {
        group: usize,
        /// Index into the group's `entries`.
        entry: usize,
        depth: usize,
    },
}

/// File column state: the sections, how they are arranged, and which
/// directories are folded.
///
/// [`Self::rows`] is kept built instead of derived per frame, because every
/// setter has to answer whether the column actually changed: the rows are
/// compared before and after a rebuild, which a caller can use to skip
/// repainting. The rebuild only runs when an input changes, and the folds are
/// keyed by directory path rather than by row, so they survive
/// [`Self::set_groups`] and whatever the sorting does to the order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FileTree {
    groups: Vec<FileGroup>,
    view: FileView,
    sort: FileSort,
    /// Substring every listed path has to contain, matched ignoring case.
    filter: String,
    /// Full paths, ending in `/`, of the folded directories.
    collapsed: HashSet<String>,
    rows: Vec<FileRow>,
    /// File rows the column lists, whatever their depth.
    visible: usize,
    /// Files the filter removed.
    hidden: usize,
}

/// One entry of a group as the column lists it: the file, where it sits in its
/// group, and its path lower-cased once for the filter and the sort.
struct Item<'a> {
    entry: &'a FileEntry,
    group: usize,
    index: usize,
    lower: String,
}

impl Item<'_> {
    fn row(&self, depth: usize) -> FileRow {
        FileRow::File {
            group: self.group,
            entry: self.index,
            depth,
        }
    }
}

/// One directory of the tree a section builds. The root carries an empty
/// `path` and is never drawn.
struct Node<'a> {
    /// Prefix shared by every file below this directory, ending in `/`.
    path: String,
    /// The last component of `path`.
    name: String,
    /// `name` lower-cased once, for the sort.
    lower: String,
    /// Files below this directory, whatever their depth.
    files: usize,
    /// Directories and files in the order the section lists them.
    children: Vec<Child<'a>>,
}

enum Child<'a> {
    Directory(Node<'a>),
    File(Item<'a>),
}

impl Node<'_> {
    fn root() -> Self {
        Self {
            path: String::new(),
            name: String::new(),
            lower: String::new(),
            files: 0,
            children: Vec::new(),
        }
    }

    /// The child directory with `path`, appended when it does not exist yet.
    fn directory_mut(&mut self, path: &str, name: &str) -> &mut Self {
        let existing = self.children.iter().position(|child| match child {
            Child::Directory(directory) => directory.path == path,
            Child::File(_) => false,
        });
        let index = existing.unwrap_or_else(|| {
            self.children.push(Child::Directory(Self {
                path: path.to_string(),
                name: name.to_string(),
                lower: name.to_lowercase(),
                files: 0,
                children: Vec::new(),
            }));
            self.children.len() - 1
        });
        match &mut self.children[index] {
            Child::Directory(directory) => directory,
            // Only a directory is ever stored under `path`, so this is
            // unreachable.
            Child::File(_) => unreachable!("directory slot holds a file"),
        }
    }

    /// Directories before files, at every level and all the way down.
    fn sort_children(&mut self, sort: FileSort) {
        self.children
            .sort_by(|left, right| compare_children(sort, left, right));
        for child in &mut self.children {
            if let Child::Directory(directory) = child {
                directory.sort_children(sort);
            }
        }
    }
}

impl FileTree {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the sections and reports whether the rows changed. Folded
    /// directories stay folded, whatever row they move to.
    pub fn set_groups(&mut self, groups: Vec<FileGroup>) -> bool {
        self.groups = groups;
        self.refresh()
    }

    pub fn groups(&self) -> &[FileGroup] {
        &self.groups
    }

    pub fn view(&self) -> FileView {
        self.view
    }

    pub fn set_view(&mut self, view: FileView) -> bool {
        if self.view == view {
            return false;
        }
        self.view = view;
        self.refresh()
    }

    pub fn sort(&self) -> FileSort {
        self.sort
    }

    pub fn set_sort(&mut self, sort: FileSort) -> bool {
        if self.sort == sort {
            return false;
        }
        self.sort = sort;
        self.refresh()
    }

    /// The query in force. The filter field keeps its text after it closes,
    /// so only tests read the tree's copy back.
    #[cfg(test)]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Narrows the column to the paths containing `query`, ignoring case, and
    /// to the renames whose old path contains it. An empty query shows every
    /// file again and hands the user their folds back.
    pub fn set_filter(&mut self, query: &str) -> bool {
        if self.filter == query {
            return false;
        }
        self.filter = query.to_string();
        self.refresh()
    }

    pub fn rows(&self) -> &[FileRow] {
        &self.rows
    }

    /// Whether no file is listed. The tree and list views still draw the
    /// section headers of an empty column.
    pub fn is_empty(&self) -> bool {
        self.visible == 0
    }

    /// Files the filter removed.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    /// Folds or unfolds the directory at `row`; `false` when that row is not a
    /// directory.
    pub fn toggle(&mut self, row: usize) -> bool {
        let Some(FileRow::Directory { path, .. }) = self.rows.get(row) else {
            return false;
        };
        let path = path.clone();
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.refresh();
        true
    }

    /// Folds every directory the sections hold, including the ones no row
    /// shows right now because a filter or another fold hides them.
    pub fn collapse_all(&mut self) -> bool {
        for entry in self.groups.iter().flat_map(|group| &group.entries) {
            let path = entry.path.as_str();
            for slash in path.match_indices('/').map(|(index, _)| index) {
                self.collapsed.insert(path[..=slash].to_string());
            }
        }
        self.refresh()
    }

    /// Opens every directory, including the ones a later
    /// [`Self::set_groups`] brings in.
    pub fn expand_all(&mut self) -> bool {
        if self.collapsed.is_empty() {
            return false;
        }
        self.collapsed.clear();
        self.refresh()
    }

    /// The file a row shows: its section, the index of the entry inside it and
    /// the entry itself.
    pub fn file_at(&self, row: usize) -> Option<(&FileGroup, usize, &FileEntry)> {
        let FileRow::File { group, entry, .. } = self.rows.get(row)? else {
            return None;
        };
        let section = self.groups.get(*group)?;
        Some((section, *entry, section.entries.get(*entry)?))
    }

    /// The row listing entry `entry` of group `group`, when it is listed.
    pub fn row_of(&self, group: usize, entry: usize) -> Option<usize> {
        self.rows.iter().position(|row| match row {
            FileRow::File {
                group: left,
                entry: right,
                ..
            } => *left == group && *right == entry,
            _ => false,
        })
    }

    /// The file row after `row`, or the first one when `row` is `None`.
    /// Headers and directories are stepped over; `None` means the end.
    pub fn next_file(&self, row: Option<usize>) -> Option<usize> {
        let start = row.map_or(0, |row| row.saturating_add(1));
        let rows = self.rows.get(start..).unwrap_or(&[]);
        rows.iter().position(is_file).map(|index| start + index)
    }

    /// The file row before `row`, or the last one when `row` is `None`.
    /// Headers and directories are stepped over; `None` means the start.
    pub fn prev_file(&self, row: Option<usize>) -> Option<usize> {
        let end = row.unwrap_or(self.rows.len());
        let rows = self.rows.get(..end).unwrap_or(&[]);
        rows.iter().rposition(is_file)
    }

    /// Builds the rows again and reports whether they changed.
    fn refresh(&mut self) -> bool {
        let (rows, visible) = self.build();
        let changed = rows != self.rows;
        self.rows = rows;
        self.visible = visible;
        self.hidden = self
            .groups
            .iter()
            .map(|group| group.entries.len())
            .sum::<usize>()
            - visible;
        changed
    }

    /// The rows of the current arrangement, plus how many files they list.
    fn build(&self) -> (Vec<FileRow>, usize) {
        let needle = self.filter.to_lowercase();
        if self.view == FileView::Combined {
            return self.combined(&needle);
        }
        // A live filter opens every directory it kept without touching the
        // folds, so a match is never hidden behind a folded node, and clearing
        // the filter hands the user their own tree back.
        let filtering = !needle.is_empty();
        let mut rows = Vec::new();
        let mut visible = 0;
        for (group, section) in self.groups.iter().enumerate() {
            let mut items = self.items(group, &section.entries, &needle);
            items.sort_by(|left, right| compare(self.sort, left, right));
            visible += items.len();
            rows.push(FileRow::Header { group });
            if self.view == FileView::List {
                rows.extend(items.iter().map(|item| item.row(0)));
                continue;
            }
            let mut root = Node::root();
            for item in items {
                let path = item.entry.path.as_str();
                insert(&mut root, item, path);
            }
            root.sort_children(self.sort);
            self.flatten(&root, 0, filtering, &mut rows);
        }
        (rows, visible)
    }

    /// Every section's files in one flat list with no headers, sorted across
    /// the sections.
    fn combined(&self, needle: &str) -> (Vec<FileRow>, usize) {
        let mut items = Vec::new();
        for (group, section) in self.groups.iter().enumerate() {
            items.extend(self.items(group, &section.entries, needle));
        }
        // The sort is stable, so equal paths keep the order of their sections
        // and a path that is staged and unstaged stays staged first.
        items.sort_by(|left, right| compare(self.sort, left, right));
        let visible = items.len();
        let rows = items.iter().map(|item| item.row(0)).collect();
        (rows, visible)
    }

    /// The entries of one group the filter keeps, in the order the group holds
    /// them.
    fn items<'a>(&self, group: usize, entries: &'a [FileEntry], needle: &str) -> Vec<Item<'a>> {
        entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                let lower = entry.path.as_str().to_lowercase();
                let shown = needle.is_empty()
                    || lower.contains(needle)
                    || entry
                        .old_path
                        .as_ref()
                        .is_some_and(|old| old.as_str().to_lowercase().contains(needle));
                shown.then_some(Item {
                    entry,
                    group,
                    index,
                    lower,
                })
            })
            .collect()
    }

    /// Appends the rows below `node`, leaving out what a folded directory
    /// holds.
    fn flatten(&self, node: &Node<'_>, depth: usize, filtering: bool, rows: &mut Vec<FileRow>) {
        for child in &node.children {
            match child {
                Child::Directory(directory) => {
                    let expanded = filtering || !self.collapsed.contains(&directory.path);
                    rows.push(FileRow::Directory {
                        path: directory.path.clone(),
                        depth,
                        expanded,
                        files: directory.files,
                    });
                    if expanded {
                        self.flatten(directory, depth + 1, filtering, rows);
                    }
                }
                Child::File(item) => rows.push(item.row(depth)),
            }
        }
    }
}

/// Whether `row` lists a file.
fn is_file(row: &FileRow) -> bool {
    matches!(row, FileRow::File { .. })
}

/// Places `item` below `node`, creating one directory per component `rest`
/// still names. A directory with a single child directory keeps its own node:
/// no path is ever compressed.
fn insert<'a>(node: &mut Node<'a>, item: Item<'a>, rest: &str) {
    node.files += 1;
    let Some(slash) = rest.find('/') else {
        node.children.push(Child::File(item));
        return;
    };
    let name = &rest[..slash];
    let path = format!("{}{name}/", node.path);
    let directory = node.directory_mut(&path, name);
    insert(directory, item, &rest[slash + 1..]);
}

/// Orders two files for `sort`.
fn compare(sort: FileSort, left: &Item<'_>, right: &Item<'_>) -> Ordering {
    let by_path = left
        .lower
        .cmp(&right.lower)
        .then_with(|| left.entry.path.as_bytes().cmp(right.entry.path.as_bytes()));
    match sort {
        FileSort::Path => by_path,
        FileSort::Status => rank(left.entry.kind)
            .cmp(&rank(right.entry.kind))
            .then(by_path),
    }
}

/// Orders the children of a directory: directories first, by name, then the
/// files in the order `sort` asks for.
fn compare_children(sort: FileSort, left: &Child<'_>, right: &Child<'_>) -> Ordering {
    match (left, right) {
        (Child::Directory(left), Child::Directory(right)) => left
            .lower
            .cmp(&right.lower)
            .then_with(|| left.name.as_bytes().cmp(right.name.as_bytes())),
        (Child::Directory(_), Child::File(_)) => Ordering::Less,
        (Child::File(_), Child::Directory(_)) => Ordering::Greater,
        (Child::File(left), Child::File(right)) => compare(sort, left, right),
    }
}

/// Position of a status letter in the order the column lists them: what was
/// added first, what needs resolving last.
fn rank(kind: ChangeKind) -> u8 {
    match kind {
        ChangeKind::Added => 0,
        ChangeKind::Copied => 1,
        ChangeKind::Renamed => 2,
        ChangeKind::Modified => 3,
        ChangeKind::TypeChanged => 4,
        ChangeKind::Deleted => 5,
        ChangeKind::Unmerged => 6,
        ChangeKind::Ignored => 7,
        ChangeKind::Unknown => 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: ChangeKind) -> FileEntry {
        FileEntry {
            path: GitPath::from(path),
            old_path: None,
            kind,
        }
    }

    /// A rename from `old_path`, the only kind that carries one.
    fn renamed(path: &str, old_path: &str) -> FileEntry {
        FileEntry {
            path: GitPath::from(path),
            old_path: Some(GitPath::from(old_path)),
            kind: ChangeKind::Renamed,
        }
    }

    fn group(label: &str, files: &[(&str, ChangeKind)]) -> FileGroup {
        FileGroup {
            label: label.to_string(),
            entries: files
                .iter()
                .map(|(path, kind)| entry(path, *kind))
                .collect(),
        }
    }

    fn tree(sections: &[FileGroup]) -> FileTree {
        let mut tree = FileTree::new();
        tree.set_groups(sections.to_vec());
        tree
    }

    /// One line per row: the section labels, the directories with their depth
    /// and file count (`+` open, `-` folded), the files with their depth.
    fn outline(tree: &FileTree) -> Vec<String> {
        tree.rows()
            .iter()
            .map(|row| match row {
                FileRow::Header { group } => format!("#{}", tree.groups()[*group].label),
                FileRow::Directory {
                    path,
                    depth,
                    expanded,
                    files,
                } => format!(
                    "{path} depth={depth} files={files} {}",
                    if *expanded { "+" } else { "-" }
                ),
                FileRow::File {
                    group,
                    entry,
                    depth,
                } => {
                    format!(
                        "{} depth={depth}",
                        tree.groups()[*group].entries[*entry].path
                    )
                }
            })
            .collect()
    }

    /// Compares the rows with a hand-written outline. The expected lines carry
    /// the indentation of the assertion, which is dropped before comparing, so
    /// the block reads like the column it describes.
    fn assert_outline(tree: &FileTree, expected: &str) {
        let expected: Vec<String> = expected
            .trim()
            .lines()
            .map(|line| line.trim().to_string())
            .collect();
        assert_eq!(outline(tree), expected);
    }

    /// The paths of the file rows, in drawing order.
    fn paths(tree: &FileTree) -> Vec<String> {
        (0..tree.rows().len())
            .filter_map(|row| tree.file_at(row))
            .map(|(_, _, entry)| entry.path.as_str().to_string())
            .collect()
    }

    /// The `(group, entry)` of every file row, in drawing order.
    fn order(tree: &FileTree) -> Vec<(usize, usize)> {
        tree.rows()
            .iter()
            .filter_map(|row| match row {
                FileRow::File { group, entry, .. } => Some((*group, *entry)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_new_column_is_a_tree_sorted_by_path_without_a_filter() {
        let mut tree = FileTree::new();
        assert_eq!(tree.view(), FileView::Tree);
        assert_eq!(tree.sort(), FileSort::Path);
        assert!(!tree.set_filter(""), "the empty filter is the default");
        assert!(tree.rows().is_empty());
        assert!(tree.is_empty());
        assert_eq!(tree.hidden(), 0);
    }

    #[test]
    fn nested_paths_get_one_node_per_component() {
        let tree = tree(&[group(
            "Staged",
            &[("src/deep/inner/mod.rs", ChangeKind::Modified)],
        )]);
        let expected = "
            #Staged
            src/ depth=0 files=1 +
            src/deep/ depth=1 files=1 +
            src/deep/inner/ depth=2 files=1 +
            src/deep/inner/mod.rs depth=3";
        assert_outline(&tree, expected);
    }

    #[test]
    fn directories_come_before_files_at_every_level() {
        let files = [
            ("b.txt", ChangeKind::Modified),
            ("a/c.txt", ChangeKind::Modified),
            ("a.txt", ChangeKind::Modified),
        ];
        let tree = tree(&[group("Staged", &files)]);
        let expected = "
            #Staged
            a/ depth=0 files=1 +
            a/c.txt depth=1
            a.txt depth=0
            b.txt depth=0";
        assert_outline(&tree, expected);
    }

    #[test]
    fn directory_names_sort_ignoring_case() {
        let files = [
            ("Zeta/one.rs", ChangeKind::Modified),
            ("alpha/two.rs", ChangeKind::Modified),
        ];
        let tree = tree(&[group("Staged", &files)]);
        let expected = "
            #Staged
            alpha/ depth=0 files=1 +
            alpha/two.rs depth=1
            Zeta/ depth=0 files=1 +
            Zeta/one.rs depth=1";
        assert_outline(&tree, expected);
    }

    #[test]
    fn path_sort_ignores_case() {
        let files = [
            ("a.txt", ChangeKind::Modified),
            ("C.txt", ChangeKind::Modified),
            ("B.txt", ChangeKind::Modified),
        ];
        assert_eq!(
            paths(&tree(&[group("Staged", &files)])),
            ["a.txt", "B.txt", "C.txt"]
        );
    }

    #[test]
    fn path_sort_breaks_equal_case_insensitive_paths_bytewise() {
        let files = [
            ("a.txt", ChangeKind::Modified),
            ("A.txt", ChangeKind::Modified),
        ];
        assert_eq!(paths(&tree(&[group("Staged", &files)])), ["A.txt", "a.txt"]);
    }

    #[test]
    fn status_sort_follows_the_letter_order() {
        let files = [
            ("z.txt", ChangeKind::Modified),
            ("a.txt", ChangeKind::Deleted),
            ("m.txt", ChangeKind::Added),
            ("b.txt", ChangeKind::Renamed),
            ("c.txt", ChangeKind::Copied),
            ("d.txt", ChangeKind::TypeChanged),
            ("e.txt", ChangeKind::Unmerged),
            ("f.txt", ChangeKind::Unknown),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        tree.set_sort(FileSort::Status);
        assert_eq!(
            paths(&tree),
            [
                "m.txt", "c.txt", "b.txt", "z.txt", "d.txt", "a.txt", "e.txt", "f.txt",
            ]
        );
    }

    #[test]
    fn status_sort_breaks_ties_by_path() {
        let files = [
            ("z.txt", ChangeKind::Modified),
            ("a.txt", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        tree.set_sort(FileSort::Status);
        assert_eq!(paths(&tree), ["a.txt", "z.txt"]);
    }

    #[test]
    fn status_sort_orders_the_files_inside_a_directory() {
        let files = [
            ("src/keep.rs", ChangeKind::Modified),
            ("src/gone.rs", ChangeKind::Deleted),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        tree.set_sort(FileSort::Status);
        let expected = "
            #Staged
            src/ depth=0 files=2 +
            src/keep.rs depth=1
            src/gone.rs depth=1";
        assert_outline(&tree, expected);
    }

    #[test]
    fn a_collapsed_directory_hides_its_descendants_and_keeps_the_count() {
        let files = [
            ("src/a.rs", ChangeKind::Modified),
            ("src/b.rs", ChangeKind::Modified),
            ("lib.rs", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        assert!(tree.toggle(1));
        let expected = "
            #Staged
            src/ depth=0 files=2 -
            lib.rs depth=0";
        assert_outline(&tree, expected);
    }

    #[test]
    fn a_collapse_survives_new_groups() {
        let files = [
            ("src/a.rs", ChangeKind::Modified),
            ("lib.rs", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        assert!(tree.toggle(1));
        let more = [
            ("src/a.rs", ChangeKind::Modified),
            ("src/b.rs", ChangeKind::Modified),
            ("lib.rs", ChangeKind::Modified),
        ];
        assert!(tree.set_groups(vec![group("Staged", &more)]));
        let expected = "
            #Staged
            src/ depth=0 files=2 -
            lib.rs depth=0";
        assert_outline(&tree, expected);
    }

    #[test]
    fn toggle_rejects_rows_that_are_not_directories() {
        let files = [("src/a.rs", ChangeKind::Modified)];
        let mut tree = tree(&[group("Staged", &files)]);
        assert!(!tree.toggle(0), "the header row");
        assert!(!tree.toggle(2), "the file row");
        assert!(!tree.toggle(9), "past the end");
        let expected = "
            #Staged
            src/ depth=0 files=1 +
            src/a.rs depth=1";
        assert_outline(&tree, expected);
    }

    #[test]
    fn collapse_all_folds_every_directory_and_expand_all_opens_them() {
        let files = [
            ("src/deep/x.rs", ChangeKind::Modified),
            ("src/a.rs", ChangeKind::Modified),
            ("lib.rs", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        let open = tree.rows().to_vec();
        assert!(tree.collapse_all());
        let folded = "
            #Staged
            src/ depth=0 files=2 -
            lib.rs depth=0";
        assert_outline(&tree, folded);
        assert!(!tree.collapse_all(), "nothing left to fold");
        // A directory another fold hid was folded as well.
        assert!(tree.toggle(1));
        let nested = "
            #Staged
            src/ depth=0 files=2 +
            src/deep/ depth=1 files=1 -
            src/a.rs depth=1
            lib.rs depth=0";
        assert_outline(&tree, nested);
        assert!(tree.expand_all());
        assert_eq!(tree.rows(), open);
        assert!(!tree.expand_all(), "nothing left to open");
    }

    #[test]
    fn a_filter_keeps_the_matches_and_prunes_the_directories_emptied_by_it() {
        let files = [
            ("src/auth/login.rs", ChangeKind::Modified),
            ("src/auth/logout.rs", ChangeKind::Modified),
            ("docs/readme.md", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        assert!(tree.set_filter("Login"));
        let expected = "
            #Staged
            src/ depth=0 files=1 +
            src/auth/ depth=1 files=1 +
            src/auth/login.rs depth=2";
        assert_outline(&tree, expected);
    }

    #[test]
    fn a_filter_matches_the_old_path_of_a_rename() {
        let mut section = group("Staged", &[("other.rs", ChangeKind::Modified)]);
        section
            .entries
            .insert(0, renamed("new/name.rs", "old/name.rs"));
        let mut tree = tree(&[section]);
        assert!(tree.set_filter("OLD/NAME"));
        assert_eq!(paths(&tree), ["new/name.rs"]);
    }

    #[test]
    fn a_filter_opens_directories_without_touching_the_folds() {
        let files = [
            ("src/auth/login.rs", ChangeKind::Modified),
            ("src/auth/logout.rs", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        assert!(tree.toggle(1));
        assert!(tree.set_filter("Login"));
        let filtered = "
            #Staged
            src/ depth=0 files=1 +
            src/auth/ depth=1 files=1 +
            src/auth/login.rs depth=2";
        assert_outline(&tree, filtered);
        // Folding belongs to the column, not to the filter: the filter only
        // overrides it while it is shown.
        assert!(tree.set_filter(""));
        let folded = "
            #Staged
            src/ depth=0 files=2 -";
        assert_outline(&tree, folded);
        // Only the node the user folded stayed folded.
        assert!(tree.toggle(1));
        let everything = "
            #Staged
            src/ depth=0 files=2 +
            src/auth/ depth=1 files=2 +
            src/auth/login.rs depth=2
            src/auth/logout.rs depth=2";
        assert_outline(&tree, everything);
    }

    #[test]
    fn list_view_lists_full_paths_under_each_header() {
        let files = [
            ("src/deep/x.rs", ChangeKind::Modified),
            ("docs/readme.md", ChangeKind::Modified),
            ("lib.rs", ChangeKind::Modified),
        ];
        let mut sections = vec![group("Staged", &files)];
        sections.push(group("Unstaged", &[("lib.rs", ChangeKind::Modified)]));
        let mut tree = tree(&sections);
        assert!(tree.set_view(FileView::List));
        let expected = "
            #Staged
            docs/readme.md depth=0
            lib.rs depth=0
            src/deep/x.rs depth=0
            #Unstaged
            lib.rs depth=0";
        assert_outline(&tree, expected);
    }

    #[test]
    fn combined_view_merges_the_sections_and_keeps_duplicate_paths() {
        let staged = [
            ("b.txt", ChangeKind::Modified),
            ("a.txt", ChangeKind::Modified),
        ];
        let sections = [
            group("Staged", &staged),
            group("Unstaged", &[("a.txt", ChangeKind::Modified)]),
        ];
        let mut tree = tree(&sections);
        assert!(tree.set_view(FileView::Combined));
        let expected = "
            a.txt depth=0
            a.txt depth=0
            b.txt depth=0";
        assert_outline(&tree, expected);
        // The equal paths keep the order of their sections.
        assert_eq!(order(&tree), [(0, 1), (1, 0), (0, 0)]);
    }

    #[test]
    fn an_empty_section_keeps_its_header_outside_the_combined_view() {
        let sections = [
            group("Staged", &[]),
            group("Unstaged", &[("src/a.rs", ChangeKind::Modified)]),
        ];
        let mut tree = tree(&sections);
        assert_outline(
            &tree,
            "
            #Staged
            #Unstaged
            src/ depth=0 files=1 +
            src/a.rs depth=1",
        );
        assert!(!tree.is_empty());
        assert!(tree.set_view(FileView::List));
        assert_outline(
            &tree,
            "
            #Staged
            #Unstaged
            src/a.rs depth=0",
        );
        assert!(tree.set_view(FileView::Combined));
        assert_outline(&tree, "src/a.rs depth=0");
    }

    #[test]
    fn hidden_counts_the_files_the_filter_removed() {
        let files = [
            ("src/a.rs", ChangeKind::Modified),
            ("src/b.rs", ChangeKind::Modified),
            ("lib.rs", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        assert_eq!(tree.hidden(), 0);
        tree.set_filter("src/");
        assert_eq!(tree.hidden(), 1);
        tree.set_filter("nope");
        assert_eq!(tree.hidden(), 3);
        assert!(tree.is_empty());
    }

    #[test]
    fn a_column_of_empty_sections_has_headers_and_no_files() {
        let tree = tree(&[group("Staged", &[])]);
        assert!(tree.is_empty());
        assert_eq!(tree.rows(), &[FileRow::Header { group: 0 }]);
        assert_eq!(tree.hidden(), 0);
    }

    #[test]
    fn row_of_finds_listed_entries_only() {
        let files = [
            ("src/a.rs", ChangeKind::Modified),
            ("src/b.rs", ChangeKind::Modified),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        assert_eq!(tree.row_of(0, 0), Some(2));
        assert_eq!(tree.row_of(0, 1), Some(3));
        assert_eq!(tree.row_of(0, 2), None, "no such entry");
        assert_eq!(tree.row_of(1, 0), None, "no such section");
        tree.set_filter("b.rs");
        assert_eq!(tree.row_of(0, 1), Some(2));
        assert_eq!(tree.row_of(0, 0), None, "filtered away");
    }

    #[test]
    fn file_at_resolves_the_entry_of_a_file_row() {
        let files = [("src/a.rs", ChangeKind::Modified)];
        let tree = tree(&[group("Staged", &files)]);
        let (section, index, entry) = tree.file_at(2).expect("a file row");
        assert_eq!(section.label, "Staged");
        assert_eq!(index, 0);
        assert_eq!(entry, &section.entries[0]);
        assert_eq!(entry.path.as_str(), "src/a.rs");
        assert_eq!(tree.file_at(0), None, "the header row");
        assert_eq!(tree.file_at(1), None, "the directory row");
        assert_eq!(tree.file_at(9), None, "past the end");
    }

    #[test]
    fn next_and_prev_file_step_over_headers_and_directories() {
        let sections = [
            group(
                "Staged",
                &[
                    ("src/a.rs", ChangeKind::Modified),
                    ("src/b.rs", ChangeKind::Modified),
                ],
            ),
            group("Unstaged", &[("c.rs", ChangeKind::Modified)]),
        ];
        let tree = tree(&sections);
        assert_eq!(tree.next_file(None), Some(2), "the first file row");
        assert_eq!(tree.next_file(Some(0)), Some(2), "from the header");
        assert_eq!(tree.next_file(Some(2)), Some(3));
        assert_eq!(tree.next_file(Some(3)), Some(5), "into the next section");
        assert_eq!(tree.next_file(Some(5)), None, "at the end");
        assert_eq!(tree.prev_file(None), Some(5), "the last file row");
        assert_eq!(tree.prev_file(Some(5)), Some(3));
        assert_eq!(tree.prev_file(Some(3)), Some(2));
        assert_eq!(tree.prev_file(Some(2)), None, "at the start");
        assert_eq!(tree.prev_file(Some(0)), None, "before the first file");
    }

    #[test]
    fn next_and_prev_file_give_nothing_without_files() {
        let tree = tree(&[group("Staged", &[])]);
        assert_eq!(tree.next_file(None), None);
        assert_eq!(tree.prev_file(None), None);
    }

    #[test]
    fn the_setters_report_whether_the_rows_changed() {
        let files = [
            ("src/a.rs", ChangeKind::Modified),
            ("z.rs", ChangeKind::Added),
        ];
        let mut tree = tree(&[group("Staged", &files)]);
        assert!(tree.set_view(FileView::List));
        assert!(!tree.set_view(FileView::List), "already a list");
        assert!(tree.set_view(FileView::Tree));
        // A directory stays above every file in the tree view, whatever the
        // order, so the status order shows in the list view.
        assert!(!tree.set_sort(FileSort::Status));
        assert!(!tree.set_sort(FileSort::Path));
        assert!(tree.set_view(FileView::List));
        assert!(tree.set_sort(FileSort::Status));
        assert!(!tree.set_sort(FileSort::Status), "already by status");
        assert!(tree.set_sort(FileSort::Path));
        assert!(tree.set_filter("src"));
        assert!(!tree.set_filter("src"), "the same query twice");
        assert!(tree.set_filter(""));
    }

    #[test]
    fn set_groups_reports_whether_the_rows_changed() {
        let files = [("a.rs", ChangeKind::Modified)];
        let mut tree = FileTree::new();
        assert!(!tree.set_groups(vec![]), "no rows either way");
        assert!(tree.set_groups(vec![group("Staged", &files)]));
        assert!(
            !tree.set_groups(vec![group("Staged", &files)]),
            "the same again"
        );
        assert_eq!(tree.groups()[0].label, "Staged");
        assert!(tree.set_groups(vec![group("Staged", &[])]));
    }
}
