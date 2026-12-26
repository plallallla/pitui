//! The selected lines of the patch on screen.
//!
//! The model is pure: it names lines the way [`crate::diff_state`] numbered
//! them — `(hunk, line)`, a hunk counting from `0` in the order the patch
//! prints its hunks and a line counting from `0` over that hunk's body lines
//! with the `\ No newline at end of file` markers left out — which is the
//! numbering [`pitui_git::desktop::select`] accepts back. Nothing here reads a
//! repository, and nothing here knows what a row on screen is: rows are what
//! [`range_between`] turns into lines and what [`crate::state::Session`] keeps
//! for the click that starts a range.

use std::collections::BTreeSet;

use pitui_git::desktop::{DiffEnd, select::HunkSelection, select::LineSelection};

use crate::diff_state::DiffView;
use crate::state::plural;

/// What the patch on screen lets its selected lines do.
///
/// Only one of the three is `true` at a time, and which one depends on what is
/// compared; see [`ops`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ops {
    /// The chosen lines go into the index: an index → worktree patch, with or
    /// without a `HEAD` behind it.
    pub stage: bool,
    /// The chosen lines come back out of the index: a `HEAD` → index patch.
    pub unstage: bool,
    /// The chosen lines in the working tree go back to what the index holds: an
    /// index → worktree patch.
    pub discard: bool,
}

/// The change lines chosen in the patch on screen, as `(hunk, line)` pairs.
///
/// Only change lines are ever chosen: a context line cannot be staged on its
/// own, so nothing hands this model one.
///
/// The line a range grows from is kept as the *row* the user clicked, because a
/// range is drawn between two rows of the view that printed them; that anchor
/// belongs to the session that owns the view, and it is forgotten whenever the
/// rows are rebuilt.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Selection {
    chosen: BTreeSet<(usize, usize)>,
}

impl Selection {
    /// Whether nothing is selected.
    pub fn is_empty(&self) -> bool {
        self.chosen.is_empty()
    }

    /// How many lines are selected.
    pub fn len(&self) -> usize {
        self.chosen.len()
    }

    /// Whether that line is one of the chosen.
    pub fn contains(&self, hunk: usize, line: usize) -> bool {
        self.chosen.contains(&(hunk, line))
    }

    /// Forgets every line; `true` when something was selected.
    pub fn clear(&mut self) -> bool {
        let had = !self.chosen.is_empty();
        self.chosen.clear();
        had
    }

    /// Forgets every line but this one, the way a click does; `true` when the
    /// set of chosen lines changed.
    pub fn set_only(&mut self, hunk: usize, line: usize) -> bool {
        if self.chosen.len() == 1 && self.chosen.contains(&(hunk, line)) {
            return false;
        }
        self.chosen.clear();
        self.chosen.insert((hunk, line));
        true
    }

    /// Selects the line, or unselects it when it was selected; `true`, as a
    /// toggle always changes the set.
    pub fn toggle(&mut self, hunk: usize, line: usize) -> bool {
        if !self.chosen.insert((hunk, line)) {
            self.chosen.remove(&(hunk, line));
        }
        true
    }

    /// Makes these lines — all of them, and no other — the selection, the way
    /// a shift-click extends a range; `true` when the set changed.
    pub fn extend_to(&mut self, lines: Vec<(usize, usize)>) -> bool {
        let chosen = lines.into_iter().collect();
        if chosen == self.chosen {
            return false;
        }
        self.chosen = chosen;
        true
    }

    /// Adds every one of these lines — a whole hunk, in the order the patch
    /// prints it — and keeps what was selected already; `true` when a line was
    /// added.
    pub fn select_hunk(&mut self, lines: Vec<(usize, usize)>) -> bool {
        let mut changed = false;
        for (hunk, line) in lines {
            changed |= self.chosen.insert((hunk, line));
        }
        changed
    }

    /// The selection as the request that carries it to Git: one entry per hunk
    /// something is selected in, in hunk order, each with its lines in order.
    pub fn to_line_selection(&self) -> LineSelection {
        let mut hunks: Vec<HunkSelection> = Vec::new();
        for (hunk, line) in self.chosen.iter().copied() {
            match hunks.last_mut().filter(|last| last.hunk == hunk) {
                Some(last) => last.lines.push(line),
                None => hunks.push(HunkSelection {
                    hunk,
                    lines: vec![line],
                }),
            }
        }
        LineSelection { hunks }
    }

    /// The range of file lines the chosen cells cover on `side` (`0` the old
    /// file, `1` the new one), 1-based and inclusive: the lowest and the
    /// highest number the chosen cells of that side carry. A side nothing
    /// chosen shows — every chosen line deleted, for the new side — gives
    /// `None`.
    pub fn line_range(&self, diff: &DiffView, side: usize) -> Option<(u32, u32)> {
        let mut range: Option<(u32, u32)> = None;
        for row in diff.rows() {
            for (cell, line) in [Some(&row.left), row.right.as_ref()]
                .into_iter()
                .zip(row.lines)
            {
                let (Some(cell), Some(line)) = (cell, line) else {
                    continue;
                };
                if !self.contains(row.hunk, line) {
                    continue;
                }
                if let Some(number) = cell.numbers[side] {
                    range = Some(match range {
                        Some((start, end)) => (start.min(number), end.max(number)),
                        None => (number, number),
                    });
                }
            }
        }
        range
    }

    /// How many hunks something is selected in.
    pub fn hunks(&self) -> usize {
        self.to_line_selection().hunks.len()
    }

    /// The count a status bar shows: `"2 lines in 2 hunks"`, `"1 line"`.
    pub fn describe(&self) -> String {
        let lines = self.chosen.len();
        if lines == 0 {
            return "No lines selected".to_string();
        }
        let count = format!("{lines} line{}", plural(lines));
        let hunks = self.hunks();
        if hunks < 2 {
            return count;
        }
        format!("{count} in {hunks} hunk{}", plural(hunks))
    }
}

/// Every change line the rows from `a` to `b` show, in the order the patch
/// prints them: the range a shift-click extends to.
///
/// Rows count over the whole patch, so a range crosses hunk headers — which name
/// no line — and a range over the side-by-side layout names both lines of a
/// modified row. A row that continues a wrapped line repeats it, and a line is
/// named once however many rows show it.
pub fn range_between(diff: &DiffView, a: usize, b: usize) -> Vec<(usize, usize)> {
    let (first, last) = if a <= b { (a, b) } else { (b, a) };
    let mut lines: Vec<(usize, usize)> = Vec::new();
    for row in first..=last {
        let Some(hunk) = diff.rows().get(row).map(|row| row.hunk) else {
            continue;
        };
        for line in diff.selectable(row).into_iter().flatten() {
            if !lines.contains(&(hunk, line)) {
                lines.push((hunk, line));
            }
        }
    }
    lines
}

/// What the selected lines of the patch on screen may do.
///
/// The comparison decides: lines are staged and discarded on an index →
/// worktree patch and unstaged on a `HEAD` → index patch. Everything else is
/// refused with a sentence the status bar shows as it is, and the first refusal
/// is the one reported.
pub fn ops(diff: &DiffView, ends: Option<(DiffEnd, DiffEnd)>) -> Result<Ops, String> {
    let ops = match ends {
        Some((DiffEnd::Index, DiffEnd::Worktree))
        | Some((DiffEnd::EmptyTree, DiffEnd::Worktree)) => Ops {
            stage: true,
            unstage: false,
            discard: true,
        },
        Some((DiffEnd::Commit(_), DiffEnd::Index)) | Some((DiffEnd::EmptyTree, DiffEnd::Index)) => {
            Ops {
                stage: false,
                unstage: true,
                discard: false,
            }
        }
        _ => {
            return Err(
                "Line-level changes apply to the working tree and the index only.".to_string(),
            );
        }
    };
    if diff.pending() {
        return Err("The patch is still loading.".to_string());
    }
    if diff.failure().is_some() {
        return Err("The patch could not be read.".to_string());
    }
    if diff.truncated() {
        return Err(
            "This patch is larger than the client reads, so its lines cannot be selected; use \
             the whole-file actions."
                .to_string(),
        );
    }
    if diff.binary() {
        return Err("The file is binary; its changes can only be applied as a whole.".to_string());
    }
    if diff.target().is_none() || diff.hunks().is_empty() {
        return Err("This file has no changed lines to select.".to_string());
    }
    if diff.options().ignore_space {
        return Err(
            "Whitespace differences are hidden in this view; turn the option off to select \
             lines."
                .to_string(),
        );
    }
    if diff.similarity().is_some() {
        return Err(
            "The file was renamed; its changes can only be applied as a whole.".to_string(),
        );
    }
    if diff.mode_change().is_some() {
        return Err(
            "The file's mode changed; its changes can only be applied as a whole.".to_string(),
        );
    }
    if diff.is_symlink() {
        return Err(
            "The path is a symlink; its changes can only be applied as a whole.".to_string(),
        );
    }
    if diff.is_gitlink() {
        return Err(
            "The path is a submodule; its changes can only be applied as a whole.".to_string(),
        );
    }
    Ok(ops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::{CommitHash, GitPath};
    use pitui_git::GitFailure;
    use pitui_git::desktop::{ChangeKind, PatchText};

    use crate::diff_state::{DiffLayout, DiffOptions, PatchRequest};
    use crate::file_tree::FileEntry;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    const LOADING: &str = "The patch is still loading.";
    const UNREADABLE: &str = "The patch could not be read.";
    const TOO_LARGE: &str = "This patch is larger than the client reads, so its lines cannot be selected; use the \
         whole-file actions.";
    const BINARY: &str = "The file is binary; its changes can only be applied as a whole.";
    const NO_CHANGES: &str = "This file has no changed lines to select.";
    const HIDDEN_SPACE: &str =
        "Whitespace differences are hidden in this view; turn the option off to select lines.";
    const RENAMED: &str = "The file was renamed; its changes can only be applied as a whole.";
    const MODE: &str = "The file's mode changed; its changes can only be applied as a whole.";
    const SYMLINK: &str = "The path is a symlink; its changes can only be applied as a whole.";
    const SUBMODULE: &str = "The path is a submodule; its changes can only be applied as a whole.";

    fn commit() -> DiffEnd {
        DiffEnd::Commit(CommitHash(HASH.to_string()))
    }

    fn entry(path: &str, kind: ChangeKind) -> FileEntry {
        FileEntry {
            path: GitPath::from(path),
            old_path: None,
            kind,
        }
    }

    /// Joins patch lines the way Git prints them: newline separated, with a
    /// trailing newline.
    fn patch(lines: &[&str]) -> String {
        let mut text = lines.join("\n");
        text.push('\n');
        text
    }

    /// A modification of `src/main.rs`: one hunk, a change among context.
    fn modification() -> String {
        patch(&[
            "diff --git a/src/main.rs b/src/main.rs",
            "index 1234567..89abcde 100644",
            "--- a/src/main.rs",
            "+++ b/src/main.rs",
            "@@ -1,4 +1,4 @@ fn main()",
            " fn main() {",
            "-    let x = 1;",
            "+    let x = 2;",
            " }",
        ])
    }

    /// Two hunks: a change among context, then a change on its own.
    fn two_hunks() -> String {
        patch(&[
            "diff --git a/x.rs b/x.rs",
            "index 1234567..89abcde 100644",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1,3 +1,3 @@",
            " a",
            "-b",
            "+B",
            "@@ -20,2 +20,2 @@",
            "-d",
            "+D",
        ])
    }

    fn ok(text: &str) -> Result<PatchText, GitFailure> {
        Ok(PatchText {
            text: text.to_string(),
            binary: false,
            truncated: false,
            old_size: None,
            new_size: None,
        })
    }

    /// A view showing `text` for `path` between two commits.
    fn shown(path: &str, kind: ChangeKind, text: &str) -> DiffView {
        let mut view = DiffView::new();
        let request = view
            .show(commit(), commit(), entry(path, kind))
            .expect("a request");
        assert!(view.apply(&request, ok(text)), "the patch applies");
        view
    }

    fn stage(diff: &DiffView) -> Result<Ops, String> {
        ops(diff, Some((DiffEnd::Index, DiffEnd::Worktree)))
    }

    fn unstage(diff: &DiffView) -> Result<Ops, String> {
        ops(diff, Some((commit(), DiffEnd::Index)))
    }

    #[test]
    fn a_selection_starts_empty_and_describes_nothing() {
        let mut selection = Selection::default();
        assert!(selection.is_empty());
        assert_eq!(selection.len(), 0);
        assert_eq!(selection.hunks(), 0);
        assert_eq!(selection.describe(), "No lines selected");
        assert_eq!(selection.to_line_selection(), LineSelection::default());
        assert!(!selection.clear(), "nothing was selected");
    }

    #[test]
    fn set_only_keeps_one_line() {
        let mut selection = Selection::default();
        assert!(selection.set_only(0, 1));
        assert!(selection.contains(0, 1));
        assert_eq!(selection.len(), 1);
        assert!(!selection.set_only(0, 1), "the same line changes nothing");
        assert!(selection.set_only(1, 0));
        assert_eq!(selection.to_line_selection().hunks[0].hunk, 1);
        assert!(!selection.contains(0, 1), "the line before is gone");
    }

    #[test]
    fn toggle_adds_and_removes() {
        let mut selection = Selection::default();
        assert!(selection.toggle(0, 1));
        assert!(selection.toggle(0, 3));
        assert_eq!(selection.len(), 2);
        assert!(selection.toggle(0, 1));
        assert!(!selection.contains(0, 1));
        assert_eq!(selection.len(), 1);
    }

    #[test]
    fn extend_to_takes_the_range_and_nothing_else() {
        let mut selection = Selection::default();
        selection.set_only(0, 0);
        assert!(selection.extend_to(vec![(0, 1), (0, 2)]));
        assert_eq!(selection.len(), 2);
        assert!(!selection.contains(0, 0));
        assert!(
            !selection.extend_to(vec![(0, 2), (0, 1)]),
            "the same lines again"
        );
    }

    #[test]
    fn to_line_selection_groups_lines_by_hunk_in_order() {
        let mut selection = Selection::default();
        for (hunk, line) in [(1, 2), (0, 3), (1, 0), (0, 1)] {
            selection.toggle(hunk, line);
        }
        assert_eq!(selection.hunks(), 2);
        assert_eq!(
            selection.to_line_selection(),
            LineSelection {
                hunks: vec![
                    HunkSelection {
                        hunk: 0,
                        lines: vec![1, 3],
                    },
                    HunkSelection {
                        hunk: 1,
                        lines: vec![0, 2],
                    },
                ],
            }
        );
    }

    #[test]
    fn describe_counts_lines_then_hunks() {
        let mut selection = Selection::default();
        selection.toggle(0, 0);
        assert_eq!(selection.describe(), "1 line");
        selection.toggle(0, 1);
        assert_eq!(selection.describe(), "2 lines");
        selection.toggle(1, 0);
        assert_eq!(selection.describe(), "3 lines in 2 hunks");
        assert!(selection.clear());
        assert!(selection.is_empty());
    }

    #[test]
    fn select_hunk_adds_every_line_it_is_given() {
        let mut selection = Selection::default();
        selection.set_only(0, 0);
        assert!(selection.select_hunk(vec![(1, 0), (1, 1)]));
        assert_eq!(selection.len(), 3, "what was selected stays selected");
        assert_eq!(selection.describe(), "3 lines in 2 hunks");
        assert!(
            !selection.select_hunk(vec![(1, 1), (1, 0)]),
            "the same lines again"
        );
        assert!(!selection.select_hunk(Vec::new()), "no lines, no change");
    }

    #[test]
    fn range_between_names_the_change_lines_of_the_rows() {
        let diff = shown("x.rs", ChangeKind::Modified, &two_hunks());
        // Row 0 is the hunk header, row 1 the context line `a`, rows 2 and 3
        // the change, row 4 the second hunk's header, rows 5 and 6 its change.
        assert_eq!(range_between(&diff, 2, 3), vec![(0, 1), (0, 2)]);
        assert_eq!(
            range_between(&diff, 0, 6),
            vec![(0, 1), (0, 2), (1, 0), (1, 1)]
        );
        assert!(range_between(&diff, 0, 1).is_empty(), "no change line yet");
        assert_eq!(range_between(&diff, 6, 2), range_between(&diff, 2, 6));
    }

    #[test]
    fn range_between_crosses_into_a_hunk_header_and_names_no_line_twice() {
        let mut diff = shown("src/main.rs", ChangeKind::Modified, &modification());
        diff.set_options(DiffOptions {
            wrap: true,
            ..diff.options()
        });
        diff.set_wrap_width(Some(4));
        // Every change line wraps over several rows; each is named once.
        let lines = range_between(&diff, 0, diff.rows().len() - 1);
        assert_eq!(lines, vec![(0, 1), (0, 2)]);
    }

    #[test]
    fn range_between_names_both_sides_of_a_split_row() {
        let mut diff = shown("src/main.rs", ChangeKind::Modified, &modification());
        diff.set_options(DiffOptions {
            layout: DiffLayout::SideBySide,
            ..diff.options()
        });
        // The paired row shows the deletion on the left and the addition on the
        // right, so a range over it names both.
        assert_eq!(range_between(&diff, 0, 3), vec![(0, 1), (0, 2)]);
    }

    #[test]
    fn line_range_names_the_file_lines_chosen_on_each_side() {
        let diff = shown("src/main.rs", ChangeKind::Modified, &modification());
        let mut chosen = Selection::default();
        chosen.extend_to(vec![(0, 1), (0, 2)]);
        assert_eq!(chosen.line_range(&diff, 0), Some((2, 2)), "the deletion");
        assert_eq!(chosen.line_range(&diff, 1), Some((2, 2)), "the addition");
        chosen.clear();
        chosen.set_only(0, 2);
        assert_eq!(
            chosen.line_range(&diff, 0),
            None,
            "nothing chosen shows on the old side"
        );
        assert_eq!(chosen.line_range(&diff, 1), Some((2, 2)));
    }

    #[test]
    fn a_working_tree_patch_stages_and_discards() {
        let diff = shown("src/main.rs", ChangeKind::Modified, &modification());
        assert_eq!(
            stage(&diff),
            Ok(Ops {
                stage: true,
                unstage: false,
                discard: true,
            })
        );
        assert_eq!(
            ops(&diff, Some((DiffEnd::EmptyTree, DiffEnd::Worktree))),
            stage(&diff),
            "an untracked file stages and discards the same way"
        );
    }

    #[test]
    fn a_staged_patch_unstages() {
        let diff = shown("src/main.rs", ChangeKind::Modified, &modification());
        assert_eq!(
            unstage(&diff),
            Ok(Ops {
                stage: false,
                unstage: true,
                discard: false,
            })
        );
        assert_eq!(
            ops(&diff, Some((DiffEnd::EmptyTree, DiffEnd::Index))),
            unstage(&diff),
            "before the first commit, too"
        );
    }

    #[test]
    fn no_comparison_or_a_commit_against_the_working_tree_allows_nothing() {
        let diff = shown("src/main.rs", ChangeKind::Modified, &modification());
        for ends in [
            None,
            Some((commit(), commit())),
            Some((commit(), DiffEnd::Worktree)),
            Some((DiffEnd::Index, DiffEnd::Index)),
            Some((DiffEnd::Worktree, DiffEnd::Index)),
        ] {
            assert_eq!(
                ops(&diff, ends),
                Err("Line-level changes apply to the working tree and the index only.".to_string())
            );
        }
    }

    #[test]
    fn a_patch_that_is_still_loading_allows_nothing() {
        let mut diff = DiffView::new();
        diff.show(
            commit(),
            DiffEnd::Index,
            entry("x.rs", ChangeKind::Modified),
        )
        .expect("a request");
        assert!(diff.pending());
        assert_eq!(stage(&diff), Err(LOADING.to_string()));
    }

    #[test]
    fn a_patch_that_could_not_be_read_allows_nothing() {
        let mut diff = DiffView::new();
        let request = diff
            .show(
                DiffEnd::Index,
                DiffEnd::Worktree,
                entry("x.rs", ChangeKind::Modified),
            )
            .expect("a request");
        assert!(diff.apply(
            &request,
            Err(GitFailure::new("git diff", "fatal: bad revision"))
        ));
        assert_eq!(stage(&diff), Err(UNREADABLE.to_string()));
    }

    #[test]
    fn a_patch_this_client_truncated_allows_no_line_selection() {
        let mut diff = DiffView::new();
        let request = diff
            .show(
                DiffEnd::Index,
                DiffEnd::Worktree,
                entry("x.rs", ChangeKind::Modified),
            )
            .expect("a request");
        assert!(diff.apply(
            &request,
            Ok(PatchText {
                truncated: true,
                ..ok(&modification()).expect("a patch")
            })
        ));
        assert!(diff.truncated());
        assert_eq!(stage(&diff), Err(TOO_LARGE.to_string()));
    }

    #[test]
    fn a_binary_file_is_a_whole_file_operation() {
        let mut diff = DiffView::new();
        let request = diff
            .show(
                DiffEnd::Index,
                DiffEnd::Worktree,
                entry("x.png", ChangeKind::Modified),
            )
            .expect("a request");
        assert!(diff.apply(
            &request,
            Ok(PatchText {
                binary: true,
                old_size: Some(12),
                new_size: Some(14),
                ..ok("").expect("a patch")
            })
        ));
        assert_eq!(stage(&diff), Err(BINARY.to_string()));
    }

    #[test]
    fn a_file_without_changes_allows_no_line_selection() {
        let empty = patch(&[
            "diff --git a/x.rs b/x.rs",
            "index 1234567..89abcde 100644",
            "--- a/x.rs",
            "+++ b/x.rs",
        ]);
        let diff = shown("x.rs", ChangeKind::Modified, &empty);
        assert!(diff.hunks().is_empty());
        assert_eq!(stage(&diff), Err(NO_CHANGES.to_string()));
    }

    #[test]
    fn hidden_whitespace_differences_allow_no_line_selection() {
        let mut diff = DiffView::new();
        diff.set_options(DiffOptions {
            ignore_space: true,
            ..diff.options()
        });
        let request = diff
            .show(
                DiffEnd::Index,
                DiffEnd::Worktree,
                entry("x.rs", ChangeKind::Modified),
            )
            .expect("a request");
        assert!(diff.apply(&request, ok(&modification())));
        assert!(diff.options().ignore_space);
        assert_eq!(stage(&diff), Err(HIDDEN_SPACE.to_string()));
    }

    #[test]
    fn a_rename_is_a_whole_file_operation() {
        let renamed = patch(&[
            "diff --git a/old.rs b/new.rs",
            "similarity index 90%",
            "rename from old.rs",
            "rename to new.rs",
            "--- a/old.rs",
            "+++ b/new.rs",
            "@@ -1,2 +1,2 @@",
            " a",
            "-b",
            "+B",
        ]);
        let diff = shown("new.rs", ChangeKind::Renamed, &renamed);
        assert_eq!(diff.similarity(), Some(90));
        assert_eq!(stage(&diff), Err(RENAMED.to_string()));
    }

    #[test]
    fn a_mode_change_is_a_whole_file_operation() {
        let chmod = patch(&[
            "diff --git a/x.rs b/x.rs",
            "old mode 100644",
            "new mode 100755",
            "--- a/x.rs",
            "+++ b/x.rs",
            "@@ -1,2 +1,2 @@",
            " a",
            "-b",
            "+B",
        ]);
        let diff = shown("x.rs", ChangeKind::Modified, &chmod);
        assert_eq!(diff.mode_change(), Some((0o100644, 0o100755)));
        assert_eq!(stage(&diff), Err(MODE.to_string()));
    }

    #[test]
    fn a_symlink_is_a_whole_file_operation() {
        let link = patch(&[
            "diff --git a/link b/link",
            "new file mode 120000",
            "index 0000000..89abcde",
            "--- /dev/null",
            "+++ b/link",
            "@@ -0,0 +1 @@",
            "+new/target",
        ]);
        let diff = shown("link", ChangeKind::Added, &link);
        assert!(diff.is_symlink());
        assert_eq!(diff.mode_change(), None);
        assert_eq!(stage(&diff), Err(SYMLINK.to_string()));
    }

    #[test]
    fn a_submodule_is_a_whole_file_operation() {
        let submodule = patch(&[
            "diff --git a/vendor/dep b/vendor/dep",
            "new file mode 160000",
            "index 0000000..89abcde",
            "--- /dev/null",
            "+++ b/vendor/dep",
            "@@ -0,0 +1 @@",
            "+Subproject commit 89abcdef0123456789abcdef0123456789abcdef",
        ]);
        let diff = shown("vendor/dep", ChangeKind::Added, &submodule);
        assert!(diff.is_gitlink());
        assert_eq!(stage(&diff), Err(SUBMODULE.to_string()));
    }

    #[test]
    fn the_first_refusal_is_the_one_reported() {
        let mut diff = DiffView::new();
        diff.set_options(DiffOptions {
            ignore_space: true,
            ..diff.options()
        });
        let request = diff
            .show(
                DiffEnd::Index,
                DiffEnd::Worktree,
                entry("x.rs", ChangeKind::Modified),
            )
            .expect("a request");
        assert!(diff.pending());
        assert_eq!(
            stage(&diff),
            Err(LOADING.to_string()),
            "before anything else"
        );
        assert!(diff.apply(
            &request,
            Ok(PatchText {
                truncated: true,
                ..ok("").expect("a patch")
            })
        ));
        assert_eq!(
            stage(&diff),
            Err(TOO_LARGE.to_string()),
            "over a hidden space"
        );
    }

    #[test]
    fn a_request_carries_the_lines_the_view_numbered() {
        let mut diff = shown("x.rs", ChangeKind::Modified, &two_hunks());
        let request: Option<PatchRequest> = diff.show(
            DiffEnd::Index,
            DiffEnd::Worktree,
            entry("x.rs", ChangeKind::Modified),
        );
        assert!(diff.apply(&request.expect("a request"), ok(&two_hunks())));
        let mut selection = Selection::default();
        selection.select_hunk(vec![(1, 0), (1, 1)]);
        assert_eq!(selection.describe(), "2 lines");
        assert_eq!(
            selection.to_line_selection(),
            LineSelection {
                hunks: vec![HunkSelection {
                    hunk: 1,
                    lines: vec![0, 1],
                }],
            }
        );
        assert_eq!(
            diff.fingerprint(),
            Some(PatchText::fingerprint(&ok(&two_hunks()).expect("a patch")))
        );
    }
}
