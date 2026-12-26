//! Sidebar ref tree: the rows the left rail lists, grouped, ordered and narrowed.
//!
//! The rail is a flat list of rows derived from the snapshot, so every rule that
//! shapes it — sections, slash grouping, sorting, filtering, pinning and
//! collapsing — is plain data here and stays testable without a GPUI context.

use std::{cmp::Ordering, collections::HashSet};

use pitui_core::{Branch, BranchKind, Tag};
use pitui_git::desktop::Stash;

/// One section of the rail, in the order it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// Refs the user pinned; first, and only present when it has rows.
    Pinned,
    Local,
    Remote,
    Tags,
    /// The stash entries, newest first as Git lists them and never sorted.
    Stashes,
}

impl Section {
    /// Caption of the section's header row.
    pub fn label(self) -> &'static str {
        match self {
            Self::Pinned => "PINNED",
            Self::Local => "LOCAL",
            Self::Remote => "REMOTE",
            Self::Tags => "TAGS",
            Self::Stashes => "STASHES",
        }
    }
}

/// Order the leaves of a section are listed in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// Alphabetical, ignoring case, so `Add` and `add` sit together.
    #[default]
    Name,
    /// Newest commit first. The strict ISO 8601 strings Git reports compare as
    /// written, which is exact as long as the offsets agree; equal dates fall
    /// back to the name so the order never depends on how Git listed the refs.
    Recent,
}

/// One row of the rail, in drawing order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefRow {
    /// Opens a section. Only produced when the section has rows below it.
    Section(Section),
    /// A group of refs sharing a path prefix.
    Group {
        /// The whole prefix ending in `/`, e.g. `"feature/auth/"`.
        path: String,
        /// `0` for a top-level group.
        depth: usize,
        /// Whether the group's own rows follow. A live filter always expands.
        expanded: bool,
        /// Leaves below the group, counted even while they are hidden.
        count: usize,
    },
    /// A branch; `index` points into the `branches` slice given to
    /// [`RefTree::rows`].
    Branch { index: usize, depth: usize },
    /// A tag; `index` points into the `tags` slice given to [`RefTree::rows`].
    Tag { index: usize, depth: usize },
    /// A stash entry; `index` points into the `stashes` slice given to
    /// [`RefTree::rows_with_stashes`].
    Stash { index: usize },
}

/// Sidebar ref tree state: what is expanded, pinned, how it is sorted and
/// narrowed.
///
/// [`Self::rows`] borrows the tree shared, because the rail renders straight
/// from that borrow, so the tree cannot remember the groups it just drew.
/// Instead of tracking every path it keeps one default expansion plus two sets
/// of exceptions: [`Self::expand_all`] and [`Self::collapse_all`] flip the
/// default and drop the exceptions, which reaches every group of the next
/// `rows` call without interior mutability and keeps the tree `Send + Sync`.
/// A group that appears later — a fetched branch, say — follows that default,
/// which is what the last bulk action asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefTree {
    /// Groups held open while the default is collapsed.
    expanded: HashSet<String>,
    /// Groups held closed while the default is expanded.
    collapsed: HashSet<String>,
    /// Expansion of every group neither set names; `true` at first, so a fresh
    /// tree shows all its refs.
    default_expanded: bool,
    /// `full_ref` of every ref shown in the Pinned section.
    pinned: HashSet<String>,
    sort: Sort,
    /// Substring every listed name has to contain, matched ignoring case.
    filter: String,
}

impl Default for RefTree {
    fn default() -> Self {
        Self {
            expanded: HashSet::new(),
            collapsed: HashSet::new(),
            default_expanded: true,
            pinned: HashSet::new(),
            sort: Sort::default(),
            filter: String::new(),
        }
    }
}

/// One ref as a section lists it: the name still carrying its group prefixes,
/// the date sorting reads, and which slice row it points at.
struct Entry<'a> {
    name: &'a str,
    date: &'a str,
    /// Name lower-cased once, for both the filter and the sort.
    lower: String,
    leaf: Leaf,
}

/// Which slice a leaf points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leaf {
    Branch(usize),
    Tag(usize),
}

impl Entry<'_> {
    fn row(&self, depth: usize) -> RefRow {
        match self.leaf {
            Leaf::Branch(index) => RefRow::Branch { index, depth },
            Leaf::Tag(index) => RefRow::Tag { index, depth },
        }
    }
}

/// One node of the hierarchy a section builds. The root carries an empty
/// `path` and is never drawn.
struct Node<'a> {
    /// Prefix shared by every leaf below this node, ending in `/`.
    path: String,
    /// Leaves below this node, whatever their depth.
    count: usize,
    /// Groups and leaves in the order the section lists them.
    children: Vec<Child<'a>>,
}

enum Child<'a> {
    Group(Node<'a>),
    Leaf(Entry<'a>),
}

impl Node<'_> {
    fn root() -> Self {
        Self {
            path: String::new(),
            count: 0,
            children: Vec::new(),
        }
    }

    /// The child group with `path`, appended when it does not exist yet.
    ///
    /// A group keeps the position of the first leaf that created it, so groups
    /// come out ordered by their newest leaf under [`Sort::Recent`] and by name
    /// under [`Sort::Name`].
    fn group_mut(&mut self, path: &str) -> &mut Self {
        let existing = self.children.iter().position(|child| match child {
            Child::Group(group) => group.path == path,
            Child::Leaf(_) => false,
        });
        let index = existing.unwrap_or_else(|| {
            let node = Self {
                path: path.to_string(),
                count: 0,
                children: Vec::new(),
            };
            self.children.push(Child::Group(node));
            self.children.len() - 1
        });
        match &mut self.children[index] {
            Child::Group(group) => group,
            // Only a group is ever stored under `path`, so this is unreachable.
            Child::Leaf(_) => unreachable!("group slot holds a leaf"),
        }
    }
}

impl RefTree {
    /// Every row the rail draws, skipping the sections that have nothing to
    /// show. Pinned refs are listed once, in their own section, and a filter
    /// keeps the matches plus the groups above them.
    pub fn rows(&self, branches: &[Branch], tags: &[Tag]) -> Vec<RefRow> {
        self.rows_with_stashes(branches, tags, &[])
    }

    /// [`Self::rows`] with the stash entries below the tags, in Git's order:
    /// the newest first whatever the sort, since an entry's place in the list
    /// is its history. A filter keeps the entries whose subject holds it.
    pub fn rows_with_stashes(
        &self,
        branches: &[Branch],
        tags: &[Tag],
        stashes: &[Stash],
    ) -> Vec<RefRow> {
        let needle = self.filter.to_lowercase();
        let filtering = !needle.is_empty();
        let mut pinned = Vec::new();
        let mut local = Vec::new();
        let mut remote = Vec::new();
        let mut tagged = Vec::new();
        for (index, branch) in branches.iter().enumerate() {
            let leaf = Leaf::Branch(index);
            let name = &branch.name.0;
            let date = &branch.commit_date;
            let Some(entry) = self.entry(name, date, leaf, &needle) else {
                continue;
            };
            if self.is_pinned(&branch.full_ref) {
                pinned.push(entry);
            } else {
                match branch.kind {
                    BranchKind::Local => local.push(entry),
                    BranchKind::Remote => remote.push(entry),
                }
            }
        }
        for (index, tag) in tags.iter().enumerate() {
            let leaf = Leaf::Tag(index);
            let date = &tag.date;
            let Some(entry) = self.entry(&tag.name, date, leaf, &needle) else {
                continue;
            };
            if self.is_pinned(&tag.full_ref) {
                pinned.push(entry);
            } else {
                tagged.push(entry);
            }
        }
        let mut rows = Vec::new();
        self.section(Section::Pinned, pinned, filtering, &mut rows);
        self.section(Section::Local, local, filtering, &mut rows);
        self.section(Section::Remote, remote, filtering, &mut rows);
        self.section(Section::Tags, tagged, filtering, &mut rows);
        let stashed: Vec<usize> = stashes
            .iter()
            .enumerate()
            .filter(|(_, stash)| {
                needle.is_empty() || stash.subject.to_lowercase().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect();
        if !stashed.is_empty() {
            rows.push(RefRow::Section(Section::Stashes));
            rows.extend(stashed.into_iter().map(|index| RefRow::Stash { index }));
        }
        rows
    }

    /// Builds one section's rows: header, then the grouped leaves in order.
    fn section(
        &self,
        section: Section,
        mut entries: Vec<Entry<'_>>,
        filtering: bool,
        rows: &mut Vec<RefRow>,
    ) {
        if entries.is_empty() {
            return;
        }
        entries.sort_by(|left, right| compare(self.sort, left, right));
        rows.push(RefRow::Section(section));
        let mut root = Node::root();
        for entry in entries {
            insert(&mut root, entry);
        }
        self.flatten(&root, 0, filtering, rows);
    }

    /// One leaf of a section, or `None` when the filter drops it.
    fn entry<'a>(
        &self,
        name: &'a str,
        date: &'a str,
        leaf: Leaf,
        needle: &str,
    ) -> Option<Entry<'a>> {
        let lower = name.to_lowercase();
        if !needle.is_empty() && !lower.contains(needle) {
            return None;
        }
        Some(Entry {
            name,
            date,
            lower,
            leaf,
        })
    }

    /// Appends the rows below `node`, leaving out what a collapsed group holds.
    /// A live filter expands every group it kept without touching the state, so
    /// clearing the filter hands the user their folding back.
    fn flatten(&self, node: &Node<'_>, depth: usize, filtering: bool, rows: &mut Vec<RefRow>) {
        for child in &node.children {
            match child {
                Child::Group(group) => {
                    let expanded = filtering || self.is_expanded(&group.path);
                    rows.push(RefRow::Group {
                        path: group.path.clone(),
                        depth,
                        expanded,
                        count: group.count,
                    });
                    if expanded {
                        self.flatten(group, depth + 1, filtering, rows);
                    }
                }
                Child::Leaf(entry) => rows.push(entry.row(depth)),
            }
        }
    }

    /// Folds or unfolds one group, whatever the default expansion is.
    pub fn toggle_group(&mut self, path: &str) {
        self.set_expanded(path, !self.is_expanded(path));
    }

    pub fn is_expanded(&self, path: &str) -> bool {
        if self.default_expanded {
            !self.collapsed.contains(path)
        } else {
            self.expanded.contains(path)
        }
    }

    fn set_expanded(&mut self, path: &str, expanded: bool) {
        self.expanded.remove(path);
        self.collapsed.remove(path);
        if expanded != self.default_expanded {
            if expanded {
                self.expanded.insert(path.to_string());
            } else {
                self.collapsed.insert(path.to_string());
            }
        }
    }

    /// Opens every group, including the ones the next `rows` call discovers.
    pub fn expand_all(&mut self) {
        self.default_expanded = true;
        self.expanded.clear();
        self.collapsed.clear();
    }

    /// Folds every group down to its top level.
    pub fn collapse_all(&mut self) {
        self.default_expanded = false;
        self.expanded.clear();
        self.collapsed.clear();
    }

    /// Pins or unpins a ref. Pinning is keyed by `full_ref`, so it holds onto
    /// the ref itself rather than to a place in the list, and survives
    /// refreshes of the snapshot.
    pub fn toggle_pin(&mut self, full_ref: &str) {
        if !self.pinned.remove(full_ref) {
            self.pinned.insert(full_ref.to_string());
        }
    }

    pub fn is_pinned(&self, full_ref: &str) -> bool {
        self.pinned.contains(full_ref)
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }

    pub fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Narrows every section to the names containing `filter`, ignoring case.
    /// An empty string shows the full tree again.
    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_string();
    }
}

/// Places `entry` below `node`, creating the groups its name still names.
fn insert<'a>(node: &mut Node<'a>, entry: Entry<'a>) {
    let Some(slash) = entry.name.find('/') else {
        node.children.push(Child::Leaf(entry));
        return;
    };
    let path = format!("{}{}", node.path, &entry.name[..=slash]);
    let rest = &entry.name[slash + 1..];
    let group = node.group_mut(&path);
    group.count += 1;
    insert(
        group,
        Entry {
            name: rest,
            ..entry
        },
    );
}

/// Orders two leaves for `sort`: by name, or newest date first with the name
/// breaking the ties.
fn compare(sort: Sort, left: &Entry<'_>, right: &Entry<'_>) -> Ordering {
    let by_name = left
        .lower
        .cmp(&right.lower)
        .then_with(|| left.name.cmp(right.name));
    match sort {
        Sort::Name => by_name,
        Sort::Recent => right.date.cmp(left.date).then(by_name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::{BranchName, CommitHash};

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    fn branch(name: &str, date: &str) -> Branch {
        Branch {
            name: BranchName(name.to_string()),
            full_ref: format!("refs/heads/{name}"),
            kind: BranchKind::Local,
            head: CommitHash(HASH.to_string()),
            short_head: HASH[..8].to_string(),
            commit_date: date.to_string(),
            subject: "Subject".to_string(),
            is_current: false,
        }
    }

    fn remote(name: &str, date: &str) -> Branch {
        Branch {
            full_ref: format!("refs/remotes/{name}"),
            kind: BranchKind::Remote,
            ..branch(name, date)
        }
    }

    fn tag(name: &str, date: &str) -> Tag {
        Tag {
            name: name.to_string(),
            full_ref: format!("refs/tags/{name}"),
            target: CommitHash(HASH.to_string()),
            short_target: HASH[..8].to_string(),
            date: date.to_string(),
            subject: "Subject".to_string(),
            is_annotated: false,
        }
    }

    /// One line per row: the section captions, the groups with their depth and
    /// leaf count (`+` open, `-` folded), the leaves with their slice index.
    fn outline(rows: &[RefRow]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                RefRow::Section(section) => format!("#{}", section.label()),
                RefRow::Group {
                    path,
                    depth,
                    expanded,
                    count,
                } => format!(
                    "{path} depth={depth} count={count} {}",
                    if *expanded { "+" } else { "-" }
                ),
                RefRow::Branch { index, depth } => format!("branch#{index} depth={depth}"),
                RefRow::Tag { index, depth } => format!("tag#{index} depth={depth}"),
                RefRow::Stash { index } => format!("stash#{index}"),
            })
            .collect()
    }

    fn stash(index: usize, subject: &str) -> Stash {
        Stash {
            oid: CommitHash(HASH.to_string()),
            index,
            selector: format!("stash@{{{index}}}"),
            subject: subject.to_string(),
            when: "2026-12-05T10:00:00+00:00".to_string(),
            base: CommitHash(HASH.to_string()),
            index_commit: None,
            untracked_commit: None,
        }
    }

    #[test]
    fn stashes_follow_the_tags_in_gits_order_and_never_sorted() {
        let tags = [tag("v1", "2026-12-03T10:00:00+00:00")];
        let stashes = [
            stash(0, "WIP on main: 0123 init"),
            stash(1, "On main: parser fix"),
        ];
        let mut tree = RefTree::default();
        let listed = "
            #TAGS
            tag#0 depth=0
            #STASHES
            stash#0
            stash#1";
        assert_outline(&tree.rows_with_stashes(&[], &tags, &stashes), listed);
        tree.set_sort(Sort::Recent);
        assert_outline(&tree.rows_with_stashes(&[], &tags, &stashes), listed);
        assert_eq!(
            Section::Stashes.label(),
            "STASHES",
            "the caption names the section"
        );
    }

    #[test]
    fn no_stashes_no_section_and_the_plain_call_lists_none() {
        let tags = [tag("v1", "2026-12-03T10:00:00+00:00")];
        assert_outline(
            &RefTree::default().rows_with_stashes(&[], &tags, &[]),
            "
            #TAGS
            tag#0 depth=0",
        );
        assert_outline(
            &RefTree::default().rows(&[], &tags),
            "#TAGS\n            tag#0 depth=0",
        );
        assert!(
            RefTree::default()
                .rows_with_stashes(&[], &[], &[])
                .is_empty()
        );
    }

    #[test]
    fn the_filter_narrows_stashes_by_subject_and_keeps_their_indices() {
        let stashes = [
            stash(0, "WIP on main: 0123 init"),
            stash(1, "On main: parser fix"),
            stash(2, "WIP on parser: 4567 lexer"),
        ];
        let mut tree = RefTree::default();
        tree.set_filter("PARSER");
        assert_outline(
            &tree.rows_with_stashes(&[], &[], &stashes),
            "
            #STASHES
            stash#1
            stash#2",
        );
    }

    /// Compares `rows` with a hand-written outline. The expected lines carry
    /// the indentation of the assertion, which is dropped before comparing, so
    /// the block reads like the rail it describes.
    fn assert_outline(rows: &[RefRow], expected: &str) {
        let expected: Vec<String> = expected
            .trim()
            .lines()
            .map(|line| line.trim().to_string())
            .collect();
        assert_eq!(outline(rows), expected);
    }

    /// The slice indices of the leaf rows, in drawing order.
    fn order(rows: &[RefRow]) -> Vec<usize> {
        rows.iter()
            .filter_map(|row| match row {
                RefRow::Branch { index, .. } => Some(*index),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn nested_names_group_by_prefix() {
        let branches = [
            branch("main", "2026-12-01T10:00:00+00:00"),
            branch("feature/dep", "2026-12-02T10:00:00+00:00"),
            branch("feature/auth/login", "2026-12-03T10:00:00+00:00"),
        ];
        let rows = RefTree::default().rows(&branches, &[]);
        let expected = "
            #LOCAL
            feature/ depth=0 count=2 +
            feature/auth/ depth=1 count=1 +
            branch#2 depth=2
            branch#1 depth=1
            branch#0 depth=0";
        assert_outline(&rows, expected);
    }

    #[test]
    fn remote_names_group_under_their_remote() {
        let branches = [remote("origin/main", "2026-12-01T10:00:00+00:00")];
        let rows = RefTree::default().rows(&branches, &[]);
        let expected = "
            #REMOTE
            origin/ depth=0 count=1 +
            branch#0 depth=1";
        assert_outline(&rows, expected);
    }

    #[test]
    fn a_collapsed_group_hides_only_its_own_descendants() {
        let branches = [
            branch("feature/auth/login", "2026-12-01T10:00:00+00:00"),
            branch("release/1.0", "2026-12-02T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        tree.toggle_group("feature/");
        assert!(!tree.is_expanded("feature/"));
        let rows = tree.rows(&branches, &[]);
        let expected = "
            #LOCAL
            feature/ depth=0 count=1 -
            release/ depth=0 count=1 +
            branch#1 depth=1";
        assert_outline(&rows, expected);
    }

    #[test]
    fn a_filter_keeps_the_ancestors_of_a_match_and_shows_them_expanded() {
        let branches = [
            branch("feature/auth/login", "2026-12-01T10:00:00+00:00"),
            branch("feature/auth/logout", "2026-12-02T10:00:00+00:00"),
            branch("main", "2026-12-03T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        tree.collapse_all();
        tree.set_filter("Login");
        let filtered = "
            #LOCAL
            feature/ depth=0 count=1 +
            feature/auth/ depth=1 count=1 +
            branch#0 depth=2";
        assert_outline(&tree.rows(&branches, &[]), filtered);
        // Folding belongs to the tree, not to the filter: the filter only
        // overrides it while it is shown.
        assert!(!tree.is_expanded("feature/"));
        assert!(!tree.is_expanded("feature/auth/"));
        tree.set_filter("");
        let everything = "
            #LOCAL
            feature/ depth=0 count=2 -
            branch#2 depth=0";
        assert_outline(&tree.rows(&branches, &[]), everything);
    }

    #[test]
    fn a_filter_without_matches_yields_no_rows() {
        let branches = [branch("main", "2026-12-01T10:00:00+00:00")];
        let tags = [tag("v1", "2026-12-01T10:00:00+00:00")];
        let mut tree = RefTree::default();
        tree.set_filter("nope");
        assert!(tree.rows(&branches, &tags).is_empty());
    }

    #[test]
    fn empty_sections_are_skipped() {
        assert!(RefTree::default().rows(&[], &[]).is_empty());
        let tags = [tag("v1", "2026-12-01T10:00:00+00:00")];
        let rows = RefTree::default().rows(&[], &tags);
        let expected = "
            #TAGS
            tag#0 depth=0";
        assert_outline(&rows, expected);
    }

    #[test]
    fn a_pinned_branch_moves_up_and_leaves_its_section() {
        let branches = [
            branch("main", "2026-12-01T10:00:00+00:00"),
            branch("feature/one", "2026-12-02T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        tree.toggle_pin("refs/heads/feature/one");
        assert!(tree.is_pinned("refs/heads/feature/one"));
        let rows = tree.rows(&branches, &[]);
        let expected = "
            #PINNED
            feature/ depth=0 count=1 +
            branch#1 depth=1
            #LOCAL
            branch#0 depth=0";
        assert_outline(&rows, expected);
    }

    #[test]
    fn toggling_a_pin_twice_restores_the_original_rows() {
        let branches = [
            branch("main", "2026-12-01T10:00:00+00:00"),
            branch("feature/one", "2026-12-02T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        let before = tree.rows(&branches, &[]);
        tree.toggle_pin("refs/heads/main");
        tree.toggle_pin("refs/heads/main");
        assert!(!tree.is_pinned("refs/heads/main"));
        assert_eq!(tree.rows(&branches, &[]), before);
    }

    #[test]
    fn sorting_by_name_ignores_case() {
        let branches = [
            branch("zeta", "2026-12-01T10:00:00+00:00"),
            branch("Beta", "2026-12-02T10:00:00+00:00"),
            branch("alpha", "2026-12-03T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        tree.set_sort(Sort::Name);
        assert_eq!(order(&tree.rows(&branches, &[])), [2, 1, 0]);
    }

    #[test]
    fn sorting_by_recent_puts_the_newest_first_and_breaks_ties_by_name() {
        let branches = [
            branch("gamma", "2026-12-02T10:00:00+00:00"),
            branch("Beta", "2026-12-03T10:00:00+00:00"),
            branch("alpha", "2026-12-02T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        tree.set_sort(Sort::Recent);
        assert_eq!(order(&tree.rows(&branches, &[])), [1, 2, 0]);
    }

    #[test]
    fn recent_sort_orders_groups_by_their_newest_leaf() {
        let branches = [
            branch("aardvark/old", "2026-01-01T10:00:00+00:00"),
            branch("zeta/new", "2026-12-01T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        tree.set_sort(Sort::Recent);
        let rows = tree.rows(&branches, &[]);
        let expected = "
            #LOCAL
            zeta/ depth=0 count=1 +
            branch#1 depth=1
            aardvark/ depth=0 count=1 +
            branch#0 depth=1";
        assert_outline(&rows, expected);
    }

    #[test]
    fn tags_with_slashes_are_grouped() {
        let tags = [tag("release/2.0/rc1", "2026-12-01T10:00:00+00:00")];
        let rows = RefTree::default().rows(&[], &tags);
        let expected = "
            #TAGS
            release/ depth=0 count=1 +
            release/2.0/ depth=1 count=1 +
            tag#0 depth=2";
        assert_outline(&rows, expected);
    }

    #[test]
    fn a_pinned_tag_joins_the_pinned_section() {
        let branches = [branch("main", "2026-12-02T10:00:00+00:00")];
        let tags = [tag("v1", "2026-12-01T10:00:00+00:00")];
        let mut tree = RefTree::default();
        tree.toggle_pin("refs/tags/v1");
        let rows = tree.rows(&branches, &tags);
        let expected = "
            #PINNED
            tag#0 depth=0
            #LOCAL
            branch#0 depth=0";
        assert_outline(&rows, expected);
    }

    #[test]
    fn expand_all_and_collapse_all_round_trip() {
        let branches = [
            branch("feature/auth/login", "2026-12-01T10:00:00+00:00"),
            branch("main", "2026-12-02T10:00:00+00:00"),
        ];
        let mut tree = RefTree::default();
        let expanded = tree.rows(&branches, &[]);
        tree.collapse_all();
        let folded = "
            #LOCAL
            feature/ depth=0 count=1 -
            branch#1 depth=0";
        assert_outline(&tree.rows(&branches, &[]), folded);
        assert!(!tree.is_expanded("feature/auth/"));
        tree.expand_all();
        assert!(tree.is_expanded("feature/auth/"));
        assert_eq!(tree.rows(&branches, &[]), expanded);
    }

    #[test]
    fn a_toggled_group_overrides_the_bulk_expansion() {
        let branches = [branch("feature/auth/login", "2026-12-01T10:00:00+00:00")];
        let mut tree = RefTree::default();
        tree.collapse_all();
        tree.toggle_group("feature/");
        let reopened = "
            #LOCAL
            feature/ depth=0 count=1 +
            feature/auth/ depth=1 count=1 -";
        assert_outline(&tree.rows(&branches, &[]), reopened);
        tree.expand_all();
        tree.toggle_group("feature/");
        let folded = "
            #LOCAL
            feature/ depth=0 count=1 -";
        assert_outline(&tree.rows(&branches, &[]), folded);
    }

    #[test]
    fn sections_keep_their_order_labels_and_filter() {
        let branches = [
            branch("main", "2026-12-01T10:00:00+00:00"),
            remote("origin/main", "2026-12-02T10:00:00+00:00"),
        ];
        let tags = [tag("v1", "2026-12-03T10:00:00+00:00")];
        let mut tree = RefTree::default();
        tree.toggle_pin("refs/heads/main");
        let rows = tree.rows(&branches, &tags);
        let sections: Vec<Section> = rows
            .iter()
            .filter_map(|row| match row {
                RefRow::Section(section) => Some(*section),
                _ => None,
            })
            .collect();
        assert_eq!(sections, [Section::Pinned, Section::Remote, Section::Tags]);
        let labels: Vec<&str> = sections.iter().map(|section| section.label()).collect();
        assert_eq!(labels, ["PINNED", "REMOTE", "TAGS"]);
        assert_eq!(tree.filter(), "");
        tree.set_filter("ORIGIN");
        assert_eq!(tree.filter(), "ORIGIN");
        let narrowed = "
            #REMOTE
            origin/ depth=0 count=1 +
            branch#1 depth=1";
        assert_outline(&tree.rows(&branches, &tags), narrowed);
    }
}
