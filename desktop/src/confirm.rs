//! What a destructive operation asks before it runs.
//!
//! A discard, a restore, the skip or abort of an operation in progress, a
//! side taken whole, and the close of the merge editor all throw away work
//! that no reference holds, so the client shows what is about to happen and
//! waits.
//! Everything a dialog needs is decided here, as plain data: the title, the
//! lines it lists, the word on its confirming button, and whether the button
//! should look dangerous. Nothing here runs Git, and cancelling is the default
//! in the renderer — this model only ever describes.

use std::path::PathBuf;

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::discard::RestoreTarget;
use pitui_git::desktop::merge_ops::Side;

use crate::state::{display_path, plural};

/// What the user is asked to agree to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfirmKind {
    /// The chosen lines of one file go back to what the index holds.
    DiscardLines {
        path: GitPath,
        lines: usize,
        hunks: usize,
    },
    /// Tracked paths go back to the index and untracked ones leave the working
    /// tree.
    DiscardFiles {
        tracked: Vec<GitPath>,
        untracked: Vec<GitPath>,
    },
    /// Paths take the content a commit holds.
    RestoreFiles {
        paths: Vec<GitPath>,
        oid: CommitHash,
        subject: String,
        target: RestoreTarget,
    },
    /// The stopped step of a rebase, cherry-pick, revert or patch application
    /// is left out; `target` names it and `consequence` says what that costs.
    Skip { target: String, consequence: String },
    /// The whole operation in progress is undone; `operation` is its noun and
    /// `consequence` says what that costs.
    Abort {
        operation: String,
        consequence: String,
    },
    /// Every unmerged path in `paths` takes `side`'s version whole and is
    /// staged; `deleted` lists those the side has no version of, which are
    /// deleted, and `unsaved` the file the merge editor holds edits to, which
    /// go with the side taken.
    ResolveSide {
        side: Side,
        paths: Vec<GitPath>,
        deleted: Vec<GitPath>,
        unsaved: Option<GitPath>,
    },
    /// The merge editor closes without writing what was typed into `path`.
    DiscardMergeEdit { path: GitPath },
    /// The current branch moves hard to `short`, and with it the index and the
    /// working tree: the changes to `paths` are discarded. `branch` is `None`
    /// while HEAD is detached; `backup` names the ref that keeps the commits
    /// before, when one is made.
    HardReset {
        branch: Option<String>,
        short: String,
        paths: Vec<GitPath>,
        backup: Option<String>,
    },
    /// An interactive rebase rewrites `published` commits a remote already
    /// has: publishing the result takes a force push, and whoever works on
    /// `branch` from the remote has to cope with that. `branch` is `None`
    /// while HEAD is detached; `backup` names the ref that keeps the commits
    /// before, when one is made.
    RewriteHistory {
        branch: Option<String>,
        published: usize,
        backup: Option<String>,
    },
}

/// One line of the dialog: a path, what will happen to it, or a sentence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Line {
    /// A path the index holds, whose changes are discarded.
    Tracked(GitPath),
    /// A path the index does not hold, which leaves the working tree.
    Untracked(GitPath),
    /// A path a restore writes.
    Path(GitPath),
    /// Something the user should read before agreeing.
    Note(String),
}

/// A destructive operation waiting for the user's answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Confirmation {
    kind: ConfirmKind,
    backup: Option<PathBuf>,
}

/// What a restore writes, by target.
const TARGET_WORKTREE: &str = "Only the working tree is written; the index keeps its version.";
const TARGET_INDEX: &str = "Only the index is written; the working tree keeps its version.";
const TARGET_BOTH: &str = "The index and the working tree are written.";

/// Where the content that leaves the working tree can be found again.
const UNTRACKED_SAVED: &str = "Untracked files are moved into the backup folder, not deleted.";
/// The only warning there is when nothing is copied away.
const NOTHING_SAVED: &str = "Nothing is saved: the discarded content cannot be recovered.";
/// The index has no bytes of its own, so a restore of only the index copies
/// nothing even when a backup folder was named.
const INDEX_NOTHING_SAVED: &str = "The working tree is not written, so no file is copied.";
/// What an index restore overwrites that no reference holds.
const STAGED_LOST: &str = "Staged changes that were never committed are lost.";
/// What a hard reset takes that no reflog holds; the one thing the user must
/// know before agreeing.
const HARD_RESET_LOST: &str = "Nothing is saved: the discarded changes cannot be recovered. The reflog records where HEAD has been, not the working tree.";
/// A hard reset without a backup ref: the commits before stay reachable for
/// as long as Git keeps the reflog, which is not a promise.
const NO_BACKUP_REF: &str =
    "No backup branch is made; the commits before stay in the reflog of HEAD until Git prunes it.";
/// What rewriting a published commit costs everyone working on the branch.
const PUBLISHED_REWRITTEN: &str = "A force push replaces these commits on the remote; work based on them has to be rebased onto \
     the new ones.";
const NO_BACKUP_BEFORE_REWRITE: &str = "No backup branch is made; the commits before stay in the reflog of the branch until Git \
     prunes it.";

impl Confirmation {
    /// The question about `kind`, with the directory a backup is saved in when
    /// one is made.
    pub fn new(kind: ConfirmKind, backup: Option<PathBuf>) -> Self {
        Self { kind, backup }
    }

    /// What the user is asked to agree to.
    pub fn kind(&self) -> &ConfirmKind {
        &self.kind
    }

    /// The title of the dialog: what would happen, and to how much.
    pub fn title(&self) -> String {
        match &self.kind {
            ConfirmKind::DiscardLines { path, lines, .. } => {
                format!("Discard {lines} line{} of {path}?", plural(*lines))
            }
            ConfirmKind::DiscardFiles { tracked, untracked } => {
                match (tracked.len(), untracked.len()) {
                    (_, 0) => format!(
                        "Discard changes in {} path{}?",
                        tracked.len(),
                        plural(tracked.len())
                    ),
                    (0, _) => format!(
                        "Remove {} untracked file{}?",
                        untracked.len(),
                        plural(untracked.len())
                    ),
                    (changed, removed) => format!(
                        "Discard changes in {changed} path{} and remove {removed} untracked file{}?",
                        plural(changed),
                        plural(removed)
                    ),
                }
            }
            ConfirmKind::RestoreFiles { paths, oid, .. } => format!(
                "Restore {} path{} from {}?",
                paths.len(),
                plural(paths.len()),
                oid.short()
            ),
            ConfirmKind::Skip { target, .. } => format!("Skip {target}?"),
            ConfirmKind::Abort { operation, .. } => {
                format!("Abort the {operation}?")
            }
            ConfirmKind::ResolveSide { side, paths, .. } => {
                format!(
                    "Take {} for {} path{}?",
                    side.name(),
                    paths.len(),
                    plural(paths.len())
                )
            }
            ConfirmKind::DiscardMergeEdit { path } => {
                format!("Discard the edits to {path}?")
            }
            ConfirmKind::HardReset {
                branch,
                short,
                paths,
                ..
            } => {
                let count = paths.len();
                match (branch, count) {
                    (Some(branch), 1) => {
                        format!("Reset {branch} to {short} and discard the changes to 1 path?")
                    }
                    (Some(branch), count) => format!(
                        "Reset {branch} to {short} and discard the changes to {count} paths?"
                    ),
                    (None, 1) => {
                        format!("Reset HEAD to {short} and discard the changes to 1 path?")
                    }
                    (None, count) => {
                        format!("Reset HEAD to {short} and discard the changes to {count} paths?")
                    }
                }
            }
            ConfirmKind::RewriteHistory {
                branch, published, ..
            } => {
                let who = branch.as_deref().unwrap_or("HEAD");
                match published {
                    1 => format!("Rewrite 1 published commit of {who}?"),
                    count => format!("Rewrite {count} published commits of {who}?"),
                }
            }
        }
    }

    /// The body of the dialog: what it touches, then what the user should know
    /// before agreeing.
    pub fn lines(&self) -> Vec<Line> {
        match &self.kind {
            ConfirmKind::DiscardLines { .. } => self.notes(),
            ConfirmKind::DiscardFiles { tracked, untracked } => {
                let mut lines = Vec::new();
                for path in tracked {
                    push_once(&mut lines, Line::Tracked(path.clone()));
                }
                for path in untracked {
                    push_once(&mut lines, Line::Untracked(path.clone()));
                }
                if !untracked.is_empty() && self.backup.is_some() {
                    lines.push(Line::Note(UNTRACKED_SAVED.to_string()));
                }
                lines.extend(self.notes());
                lines
            }
            ConfirmKind::RestoreFiles { paths, target, .. } => {
                let mut lines = Vec::new();
                for path in paths {
                    push_once(&mut lines, Line::Path(path.clone()));
                }
                lines.push(Line::Note(target_note(*target).to_string()));
                if matches!(target, RestoreTarget::Index | RestoreTarget::Both) {
                    lines.push(Line::Note(STAGED_LOST.to_string()));
                }
                lines.extend(self.notes());
                lines
            }
            ConfirmKind::Skip { consequence, .. } | ConfirmKind::Abort { consequence, .. } => {
                vec![
                    Line::Note(consequence.clone()),
                    Line::Note(NOTHING_SAVED.to_string()),
                ]
            }
            ConfirmKind::ResolveSide {
                side,
                deleted,
                unsaved,
                ..
            } => {
                let mut lines: Vec<Line> = deleted
                    .iter()
                    .map(|path| Line::Path(path.clone()))
                    .collect();
                if !deleted.is_empty() {
                    lines.push(Line::Note(format!(
                        "{} has no version of the{}: {} deleted.",
                        capitalize(side.name()),
                        if deleted.len() == 1 { "m" } else { "se" },
                        if deleted.len() == 1 {
                            "it is"
                        } else {
                            "they are"
                        }
                    )));
                }
                if let Some(path) = unsaved {
                    lines.push(Line::Note(format!(
                        "Unsaved edits to {path} in the merge editor are discarded."
                    )));
                }
                lines.extend(self.notes());
                lines
            }
            ConfirmKind::DiscardMergeEdit { .. } => self.notes(),
            ConfirmKind::HardReset { paths, backup, .. } => {
                let mut lines: Vec<Line> =
                    paths.iter().map(|path| Line::Path(path.clone())).collect();
                lines.push(Line::Note(HARD_RESET_LOST.to_string()));
                lines.push(Line::Note(match backup {
                    Some(backup) => format!(
                        "The commits before stay on {backup}, which holds committed history only."
                    ),
                    None => NO_BACKUP_REF.to_string(),
                }));
                lines
            }
            ConfirmKind::RewriteHistory { backup, .. } => {
                vec![
                    Line::Note(PUBLISHED_REWRITTEN.to_string()),
                    Line::Note(match backup {
                        Some(backup) => format!(
                            "The commits before stay on {backup}, which holds committed history \
                             only."
                        ),
                        None => NO_BACKUP_BEFORE_REWRITE.to_string(),
                    }),
                ]
            }
        }
    }

    /// The warnings that close the dialog: where a copy is, or that there is
    /// none. Only the working tree has bytes that exist nowhere else, so a
    /// restore of the index alone copies nothing and says so.
    fn notes(&self) -> Vec<Line> {
        let copied = !matches!(
            &self.kind,
            ConfirmKind::RestoreFiles {
                target: RestoreTarget::Index,
                ..
            }
        );
        vec![Line::Note(match (&self.backup, copied) {
            (Some(dir), true) => {
                format!(
                    "A copy of every discarded file is saved in {}.",
                    display_path(dir)
                )
            }
            (None, _) => NOTHING_SAVED.to_string(),
            (Some(_), false) => INDEX_NOTHING_SAVED.to_string(),
        })]
    }

    /// The word on the button that goes ahead.
    pub fn confirm_label(&self) -> &'static str {
        match &self.kind {
            ConfirmKind::DiscardLines { .. } => "Discard",
            ConfirmKind::DiscardFiles { tracked, .. } if tracked.is_empty() => "Remove",
            ConfirmKind::DiscardFiles { .. } => "Discard",
            ConfirmKind::RestoreFiles { .. } => "Restore",
            ConfirmKind::Skip { .. } => "Skip",
            ConfirmKind::Abort { .. } => "Abort",
            ConfirmKind::ResolveSide { side, .. } => match side {
                Side::Ours => "Take ours",
                Side::Theirs => "Take theirs",
            },
            ConfirmKind::DiscardMergeEdit { .. } => "Discard",
            ConfirmKind::HardReset { .. } => "Reset",
            ConfirmKind::RewriteHistory { .. } => "Rebase",
        }
    }

    /// What a restore writes; `None` for a discard.
    pub fn restore_target(&self) -> Option<RestoreTarget> {
        match &self.kind {
            ConfirmKind::RestoreFiles { target, .. } => Some(*target),
            _ => None,
        }
    }

    /// Changes what the restore writes; `true` when it changed. A discard has
    /// no target, so nothing changes there.
    pub fn set_restore_target(&mut self, target: RestoreTarget) -> bool {
        let ConfirmKind::RestoreFiles {
            target: current, ..
        } = &mut self.kind
        else {
            return false;
        };
        if *current == target {
            return false;
        }
        *current = target;
        true
    }

    /// Whether the operation throws content away, which the renderer colours as
    /// a danger.
    pub fn is_discard(&self) -> bool {
        match &self.kind {
            ConfirmKind::DiscardLines { .. }
            | ConfirmKind::DiscardFiles { .. }
            | ConfirmKind::Skip { .. }
            | ConfirmKind::Abort { .. }
            | ConfirmKind::DiscardMergeEdit { .. }
            | ConfirmKind::HardReset { .. }
            | ConfirmKind::RewriteHistory { .. } => true,
            ConfirmKind::ResolveSide {
                deleted, unsaved, ..
            } => !deleted.is_empty() || unsaved.is_some(),
            ConfirmKind::RestoreFiles { .. } => false,
        }
    }
}

/// `word` with its first letter in upper case.
fn capitalize(word: &str) -> String {
    let mut text = word.to_string();
    if let Some(first) = text.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    text
}

/// What the target of a restore writes.
fn target_note(target: RestoreTarget) -> &'static str {
    match target {
        RestoreTarget::Worktree => TARGET_WORKTREE,
        RestoreTarget::Index => TARGET_INDEX,
        RestoreTarget::Both => TARGET_BOTH,
    }
}

/// The path a line names, if it names one.
fn line_path(line: &Line) -> Option<&GitPath> {
    match line {
        Line::Tracked(path) | Line::Untracked(path) | Line::Path(path) => Some(path),
        Line::Note(_) => None,
    }
}

/// Appends a path line, unless the same path is listed already.
fn push_once(lines: &mut Vec<Line>, line: Line) {
    let Some(path) = line_path(&line) else {
        lines.push(line);
        return;
    };
    if !lines.iter().any(|other| line_path(other) == Some(path)) {
        lines.push(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OID: &str = "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d";

    fn git_path(path: &str) -> GitPath {
        GitPath::from(path)
    }

    fn oid() -> CommitHash {
        CommitHash(OID.to_string())
    }

    fn backup() -> PathBuf {
        PathBuf::from("/Users/me/.local/share/pitui/backups")
    }

    fn discard_lines(backup: Option<PathBuf>) -> Confirmation {
        Confirmation::new(
            ConfirmKind::DiscardLines {
                path: git_path("src/main.rs"),
                lines: 3,
                hunks: 2,
            },
            backup,
        )
    }

    fn discard_files(
        tracked: &[&str],
        untracked: &[&str],
        backup: Option<PathBuf>,
    ) -> Confirmation {
        Confirmation::new(
            ConfirmKind::DiscardFiles {
                tracked: tracked.iter().map(|path| git_path(path)).collect(),
                untracked: untracked.iter().map(|path| git_path(path)).collect(),
            },
            backup,
        )
    }

    fn restore(paths: &[&str], backup: Option<PathBuf>) -> Confirmation {
        Confirmation::new(
            ConfirmKind::RestoreFiles {
                paths: paths.iter().map(|path| git_path(path)).collect(),
                oid: oid(),
                subject: "Add the thing".to_string(),
                target: RestoreTarget::Worktree,
            },
            backup,
        )
    }

    #[test]
    fn a_discard_of_lines_asks_about_those_lines() {
        let confirm = discard_lines(Some(backup()));
        assert_eq!(confirm.title(), "Discard 3 lines of src/main.rs?");
        assert_eq!(confirm.confirm_label(), "Discard");
        assert!(confirm.is_discard());
        assert_eq!(confirm.restore_target(), None);
        let mut confirm = confirm;
        assert!(!confirm.set_restore_target(RestoreTarget::Both));
    }

    #[test]
    fn one_line_and_one_path_are_singular() {
        let mut confirm = discard_lines(None);
        confirm.kind = ConfirmKind::DiscardLines {
            path: git_path("x.rs"),
            lines: 1,
            hunks: 1,
        };
        assert_eq!(confirm.title(), "Discard 1 line of x.rs?");
        assert_eq!(
            discard_files(&["x.rs"], &[], None).title(),
            "Discard changes in 1 path?"
        );
        assert_eq!(
            discard_files(&[], &["y.rs"], None).title(),
            "Remove 1 untracked file?"
        );
        assert_eq!(
            restore(&["x.rs"], None).title(),
            "Restore 1 path from 1a2b3c4d?"
        );
    }

    #[test]
    fn a_discard_of_files_is_titled_by_what_it_touches() {
        assert_eq!(
            discard_files(&["a.rs", "b.rs"], &[], None).title(),
            "Discard changes in 2 paths?"
        );
        assert_eq!(
            discard_files(&[], &["notes.md", "a.png"], None).title(),
            "Remove 2 untracked files?"
        );
        assert_eq!(
            discard_files(&["a.rs"], &["notes.md", "a.png"], None).title(),
            "Discard changes in 1 path and remove 2 untracked files?"
        );
        assert_eq!(
            discard_files(&["a.rs"], &[], None).confirm_label(),
            "Discard"
        );
        assert_eq!(
            discard_files(&[], &["a.rs"], None).confirm_label(),
            "Remove"
        );
        assert!(discard_files(&["a.rs"], &["b.rs"], None).is_discard());
    }

    #[test]
    fn a_restore_is_titled_with_the_commit() {
        let confirm = restore(&["a.rs", "b.rs", "c.rs"], None);
        assert_eq!(confirm.title(), "Restore 3 paths from 1a2b3c4d?");
        assert_eq!(confirm.confirm_label(), "Restore");
        assert!(!confirm.is_discard());
    }

    #[test]
    fn a_skip_and_an_abort_are_titled_by_what_they_cost() {
        let skip = Confirmation::new(
            ConfirmKind::Skip {
                target: "e96b2fd feat2".to_string(),
                consequence: "Its changes are left out of the replayed history of feature. 2 more steps follow.".to_string(),
            },
            None,
        );
        assert_eq!(skip.title(), "Skip e96b2fd feat2?");
        assert_eq!(skip.confirm_label(), "Skip");
        assert!(skip.is_discard());
        assert_eq!(skip.restore_target(), None);
        assert_eq!(
            skip.lines(),
            vec![
                Line::Note(
                    "Its changes are left out of the replayed history of feature. 2 more steps follow."
                        .to_string()
                ),
                Line::Note(NOTHING_SAVED.to_string()),
            ]
        );
        let abort = Confirmation::new(
            ConfirmKind::Abort {
                operation: "rebase".to_string(),
                consequence: "Branch feature goes back to where it started.".to_string(),
            },
            Some(backup()),
        );
        assert_eq!(abort.title(), "Abort the rebase?");
        assert_eq!(abort.confirm_label(), "Abort");
        assert!(abort.is_discard());
        assert_eq!(
            abort.lines()[1],
            Line::Note(NOTHING_SAVED.to_string()),
            "a backup folder, if one is ever named, is not one for these"
        );
    }

    #[test]
    fn a_discard_of_lines_lists_nothing_but_the_notes() {
        let confirm = discard_lines(Some(backup()));
        assert_eq!(
            confirm.lines(),
            vec![Line::Note(
                "A copy of every discarded file is saved in \
                 /Users/me/.local/share/pitui/backups."
                    .to_string()
            )]
        );
        assert_eq!(
            discard_lines(None).lines(),
            vec![Line::Note(
                "Nothing is saved: the discarded content cannot be recovered.".to_string()
            )]
        );
    }

    #[test]
    fn a_discard_of_files_lists_tracked_paths_before_untracked_ones() {
        let confirm = discard_files(&["b.rs", "a.rs"], &["z.png", "y.md"], None);
        assert_eq!(
            confirm.lines(),
            vec![
                Line::Tracked(git_path("b.rs")),
                Line::Tracked(git_path("a.rs")),
                Line::Untracked(git_path("z.png")),
                Line::Untracked(git_path("y.md")),
                Line::Note(
                    "Nothing is saved: the discarded content cannot be recovered.".to_string()
                ),
            ]
        );
    }

    #[test]
    fn every_path_is_listed_once() {
        let confirm = discard_files(&["a.rs", "a.rs"], &["a.rs", "b.rs"], None);
        assert_eq!(
            confirm.lines(),
            vec![
                Line::Tracked(git_path("a.rs")),
                Line::Untracked(git_path("b.rs")),
                Line::Note(
                    "Nothing is saved: the discarded content cannot be recovered.".to_string()
                ),
            ]
        );
    }

    #[test]
    fn untracked_files_are_said_to_be_saved_only_when_they_are() {
        let saved = discard_files(&["a.rs"], &["b.rs"], Some(backup())).lines();
        assert_eq!(
            saved,
            vec![
                Line::Tracked(git_path("a.rs")),
                Line::Untracked(git_path("b.rs")),
                Line::Note(UNTRACKED_SAVED.to_string()),
                Line::Note(
                    "A copy of every discarded file is saved in \
                     /Users/me/.local/share/pitui/backups."
                        .to_string()
                ),
            ]
        );
        let unsaved = discard_files(&["a.rs"], &["b.rs"], None).lines();
        assert_eq!(unsaved.len(), 3, "no word about a folder there is");
        assert!(!unsaved.contains(&Line::Note(UNTRACKED_SAVED.to_string())));
        // Tracked paths alone say nothing about untracked files.
        let tracked = discard_files(&["a.rs"], &[], Some(backup())).lines();
        assert!(!tracked.contains(&Line::Note(UNTRACKED_SAVED.to_string())));
    }

    #[test]
    fn a_restore_lists_its_paths_then_what_is_written() {
        let confirm = restore(&["a.rs", "b.rs"], None);
        assert_eq!(
            confirm.lines(),
            vec![
                Line::Path(git_path("a.rs")),
                Line::Path(git_path("b.rs")),
                Line::Note(TARGET_WORKTREE.to_string()),
                Line::Note(
                    "Nothing is saved: the discarded content cannot be recovered.".to_string()
                ),
            ]
        );
    }

    #[test]
    fn the_target_decides_what_the_restore_says_it_writes() {
        let mut confirm = restore(&["a.rs"], Some(backup()));
        assert_eq!(confirm.restore_target(), Some(RestoreTarget::Worktree));
        assert_eq!(confirm.lines()[1], Line::Note(TARGET_WORKTREE.to_string()));
        assert!(confirm.set_restore_target(RestoreTarget::Index));
        assert_eq!(confirm.restore_target(), Some(RestoreTarget::Index));
        assert_eq!(
            confirm.lines(),
            vec![
                Line::Path(git_path("a.rs")),
                Line::Note(TARGET_INDEX.to_string()),
                Line::Note(STAGED_LOST.to_string()),
                Line::Note(INDEX_NOTHING_SAVED.to_string()),
            ],
            "nothing is copied for the index alone, and what it held is gone"
        );
        assert!(confirm.set_restore_target(RestoreTarget::Both));
        assert_eq!(confirm.lines()[1], Line::Note(TARGET_BOTH.to_string()));
        assert_eq!(confirm.lines()[2], Line::Note(STAGED_LOST.to_string()));
        assert_eq!(
            confirm.lines()[3],
            Line::Note(
                "A copy of every discarded file is saved in \
                 /Users/me/.local/share/pitui/backups."
                    .to_string()
            )
        );
        assert!(
            !confirm.set_restore_target(RestoreTarget::Both),
            "the same target again"
        );
        assert_eq!(
            confirm.title(),
            "Restore 1 path from 1a2b3c4d?",
            "the title stays"
        );
    }

    #[test]
    fn taking_a_side_lists_what_it_deletes_and_what_it_throws_away() {
        let plain = Confirmation::new(
            ConfirmKind::ResolveSide {
                side: Side::Theirs,
                paths: vec![git_path("a.txt")],
                deleted: Vec::new(),
                unsaved: None,
            },
            None,
        );
        assert_eq!(plain.title(), "Take theirs for 1 path?");
        assert_eq!(plain.confirm_label(), "Take theirs");
        assert!(!plain.is_discard());
        assert_eq!(plain.lines(), [Line::Note(NOTHING_SAVED.to_string())]);
        assert_eq!(
            plain.kind(),
            &ConfirmKind::ResolveSide {
                side: Side::Theirs,
                paths: vec![git_path("a.txt")],
                deleted: Vec::new(),
                unsaved: None,
            }
        );

        let deleting = Confirmation::new(
            ConfirmKind::ResolveSide {
                side: Side::Ours,
                paths: vec![git_path("a.txt"), git_path("src/b.rs"), git_path("c.txt")],
                deleted: vec![git_path("src/b.rs"), git_path("c.txt")],
                unsaved: Some(git_path("a.txt")),
            },
            None,
        );
        assert_eq!(deleting.title(), "Take ours for 3 paths?");
        assert!(deleting.is_discard());
        assert_eq!(
            deleting.lines(),
            [
                Line::Path(git_path("src/b.rs")),
                Line::Path(git_path("c.txt")),
                Line::Note("Ours has no version of these: they are deleted.".to_string()),
                Line::Note("Unsaved edits to a.txt in the merge editor are discarded.".to_string()),
                Line::Note(NOTHING_SAVED.to_string()),
            ]
        );
    }

    #[test]
    fn closing_the_merge_editor_asks_about_the_edits() {
        let confirm = Confirmation::new(
            ConfirmKind::DiscardMergeEdit {
                path: git_path("src/a.rs"),
            },
            None,
        );
        assert_eq!(confirm.title(), "Discard the edits to src/a.rs?");
        assert_eq!(confirm.confirm_label(), "Discard");
        assert!(confirm.is_discard());
        assert_eq!(confirm.lines(), [Line::Note(NOTHING_SAVED.to_string())]);
        assert_eq!(confirm.restore_target(), None);
    }

    #[test]
    fn rewriting_published_commits_asks_about_the_force_push() {
        let confirm = Confirmation::new(
            ConfirmKind::RewriteHistory {
                branch: Some("main".to_string()),
                published: 3,
                backup: Some("backup/main-1".to_string()),
            },
            None,
        );
        assert_eq!(confirm.title(), "Rewrite 3 published commits of main?");
        assert_eq!(confirm.confirm_label(), "Rebase");
        assert!(confirm.is_discard());
        assert_eq!(
            confirm.lines(),
            [
                Line::Note(PUBLISHED_REWRITTEN.to_string()),
                Line::Note(
                    "The commits before stay on backup/main-1, which holds committed history \
                     only."
                        .to_string()
                ),
            ]
        );
        let one = Confirmation::new(
            ConfirmKind::RewriteHistory {
                branch: None,
                published: 1,
                backup: None,
            },
            None,
        );
        assert_eq!(one.title(), "Rewrite 1 published commit of HEAD?");
        assert_eq!(
            one.lines()[1],
            Line::Note(NO_BACKUP_BEFORE_REWRITE.to_string())
        );
    }

    #[test]
    fn a_hard_reset_asks_about_the_paths_and_never_promises_them_back() {
        let confirm = Confirmation::new(
            ConfirmKind::HardReset {
                branch: Some("main".to_string()),
                short: "abc12345".to_string(),
                paths: vec![git_path("a.txt"), git_path("src/b.rs")],
                backup: Some("backup/main-1".to_string()),
            },
            None,
        );
        assert_eq!(
            confirm.title(),
            "Reset main to abc12345 and discard the changes to 2 paths?"
        );
        assert_eq!(confirm.confirm_label(), "Reset");
        assert!(confirm.is_discard());
        assert_eq!(
            confirm.lines(),
            [
                Line::Path(git_path("a.txt")),
                Line::Path(git_path("src/b.rs")),
                Line::Note(HARD_RESET_LOST.to_string()),
                Line::Note(
                    "The commits before stay on backup/main-1, which holds committed history \
                     only."
                        .to_string()
                ),
            ]
        );
        // Without a backup ref the reflog is named as what it is: not a promise.
        let bare = Confirmation::new(
            ConfirmKind::HardReset {
                branch: None,
                short: "abc12345".to_string(),
                paths: vec![git_path("a.txt")],
                backup: None,
            },
            None,
        );
        assert_eq!(
            bare.title(),
            "Reset HEAD to abc12345 and discard the changes to 1 path?"
        );
        assert_eq!(
            bare.lines().last(),
            Some(&Line::Note(NO_BACKUP_REF.to_string()))
        );
    }
}
