//! What the client asks before it moves a ref or the worktree, as plain data:
//! the dialogs about branches and tags — switching with local changes, naming
//! a new branch or tag, renaming, deleting, choosing an upstream — and about
//! stashes — saving, renaming, deleting — the job each answer becomes, and
//! the sentences the results read as. Nothing here runs Git;
//! [`crate::git_io::run_ref`] does, and its answer comes back through
//! [`crate::state::Session::finish_ref`].
//!
//! The name checks here catch what a user can fix while typing; Git's own
//! `check-ref-format` is the final judge and its sentence is what a dialog
//! shows when Git refuses.

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{
    bisect_ops::Mark,
    merge_ops::{MergeRequest, RebaseRequest, Side},
    pick_ops::{PickRequest, RevertRequest},
    ref_ops::{Changes, Deletion, Start, SwitchTarget, TagDetails, Track, Which},
    reset_ops::ResetMode,
    todo_ops::InteractiveRebase,
};

use crate::merge_dialogs::{MergeDraft, RebaseDraft};
use crate::pick_dialogs::{PickDraft, ResetDraft};
use crate::state::plural;
use crate::text_input::TextInput;
use crate::todo_dialogs::TodoDraft;

/// A ref operation waiting for the user's answer. The fields are the user's,
/// kept as typed while the job runs and after Git refused, so a refusal never
/// costs what was written.
#[derive(Clone, Debug, PartialEq)]
pub enum RefDialog {
    /// A switch Git may refuse because of the working tree: whether the local
    /// changes travel with it or are stashed and put back afterwards.
    Switch {
        target: SwitchTarget,
        /// What is switched to, as the title names it.
        label: String,
        /// Tracked paths with changes, staged or not.
        changes: usize,
        choice: Changes,
        /// Why Git refused the last answer, when it did.
        error: Option<String>,
    },
    NewBranch {
        start: Start,
        /// Where the branch starts, as the dialog names it.
        start_label: String,
        name: TextInput,
        /// Set the upstream when the start is a remote-tracking ref; never
        /// offered otherwise.
        can_track: bool,
        track: bool,
        error: Option<String>,
    },
    RenameBranch {
        old: String,
        name: TextInput,
        error: Option<String>,
    },
    /// Branches to delete, each with its own outcome once Git answered.
    DeleteBranches {
        names: Vec<String>,
        which: Which,
        error: Option<String>,
    },
    DeleteTags {
        names: Vec<String>,
        error: Option<String>,
    },
    /// A tag at a commit; a message makes it annotated, none lightweight.
    NewTag {
        target: CommitHash,
        /// The commit as the dialog names it.
        target_label: String,
        name: TextInput,
        message: TextInput,
        error: Option<String>,
    },
    /// The remote branch a local branch is to track.
    SetUpstream {
        branch: String,
        name: TextInput,
        error: Option<String>,
    },
    /// What a tag says about itself, read by Git when the dialog opened:
    /// `None` until Git answered.
    TagDetails {
        name: String,
        details: Option<Result<TagDetails, String>>,
    },
    /// Saving the working tree to a new stash: a message of its own, whether
    /// untracked files go in, whether the index keeps what it holds, or only
    /// what is staged. `paths` is `Some` for a partial stash of those files
    /// alone; the rest of the working tree stays as it is.
    StashSave {
        message: TextInput,
        untracked: bool,
        keep_index: bool,
        staged_only: bool,
        paths: Option<Vec<GitPath>>,
        error: Option<String>,
    },
    /// A stash entry's new message. Git lists an entry by the reflog line
    /// that holds it, and the only way to write one is to store the entry
    /// again: it comes back with the same content under a new commit id, at
    /// the top of the list.
    StashRename {
        oid: CommitHash,
        /// The entry as the dialog's title names it, `stash@{2}`.
        label: String,
        message: TextInput,
        error: Option<String>,
    },
    /// Stash entries to delete, each with its own outcome once Git answered.
    DeleteStashes {
        /// The entries as the dialog names them: `stash@{2}` and its subject.
        labels: Vec<String>,
        oids: Vec<CommitHash>,
        error: Option<String>,
    },
    /// Merging a branch, a tag or a commit into the current branch: the source
    /// named first, the strategy, and what Git predicts for it; see
    /// [`crate::merge_dialogs`].
    Merge(MergeDraft),
    /// Rebasing the current branch onto a commit: what Git would replay and
    /// where it would stop.
    Rebase(RebaseDraft),
    /// Cherry-picking or reverting commits onto the current branch: which
    /// commits in which order, and what Git predicts for them; see
    /// [`crate::pick_dialogs`].
    Pick(PickDraft),
    /// Resetting the current branch to a commit: the mode, what it touches,
    /// and the backup ref that keeps the committed history it moves from.
    Reset(ResetDraft),
    /// An interactive rebase: the commits of the branch after a base, in the
    /// order and with the verbs the user gave them; see
    /// [`crate::todo_dialogs`].
    RebaseTodo(TodoDraft),
}

/// Why a stash dialog refuses to answer: the two options cannot both hold.
pub(crate) const STASH_OPTIONS_CLASH: &str = "Staged only and keep index disagree; pick one.";

/// A switch of the stash save dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StashOption {
    Untracked,
    KeepIndex,
    StagedOnly,
}

/// One ref operation, queued until Git can run it alone. Names are the user's
/// or Git's own, never a revision typed anywhere: Git validates them again.
#[derive(Clone, Debug, PartialEq)]
pub enum RefJob {
    Switch {
        target: SwitchTarget,
        changes: Changes,
    },
    CreateBranch {
        name: String,
        start: Start,
        track: bool,
    },
    RenameBranch {
        old: String,
        new: String,
    },
    DeleteBranches {
        names: Vec<String>,
        which: Which,
    },
    SetUpstream {
        branch: String,
        upstream: String,
    },
    UnsetUpstream {
        branch: String,
    },
    CreateTag {
        name: String,
        target: CommitHash,
        message: Option<String>,
    },
    DeleteTags {
        names: Vec<String>,
    },
    /// Moves the local branch to its upstream, in the worktree that has it
    /// checked out or through a local fetch; refused by Git when the two
    /// diverged or the upstream is gone.
    FastForward {
        branch: String,
    },
    /// Saves the working tree — or `paths` alone — to a new stash entry.
    StashSave {
        message: Option<String>,
        untracked: bool,
        keep_index: bool,
        staged_only: bool,
        paths: Option<Vec<GitPath>>,
    },
    /// Puts a stash entry back by its commit id; the staged state is restored
    /// with it, and a conflict keeps the entry.
    StashApply {
        oid: CommitHash,
    },
    /// [`Self::StashApply`] followed by dropping the entry, only when Git
    /// applied it cleanly.
    StashPop {
        oid: CommitHash,
    },
    /// Deletes each entry by its commit id, each with its own outcome.
    StashDrop {
        oids: Vec<CommitHash>,
    },
    /// Stores the entry again under a new message and drops the old line.
    StashRename {
        oid: CommitHash,
        message: String,
    },
    /// Merges `source` into `branch` as the request says; Git resolves the
    /// source again by name. A merge that stops on conflicts leaves them to
    /// the operation strip.
    Merge {
        request: MergeRequest,
        source: String,
        /// The branch merged into, as the notice names it.
        branch: String,
    },
    /// Rebases `branch` onto `onto` as the request says.
    Rebase {
        request: RebaseRequest,
        onto: String,
        branch: String,
    },
    /// Applies the commits of `request` onto the current branch, in order; a
    /// sequence that stops on a conflict is left to the operation strip.
    /// `branch` names where they land, `None` while HEAD is detached.
    CherryPick {
        request: PickRequest,
        branch: Option<String>,
    },
    /// Undoes the commits of `request` on the current branch, read as
    /// [`Self::CherryPick`] reads a pick.
    Revert {
        request: RevertRequest,
        branch: Option<String>,
    },
    /// Moves the current branch to `target` by `mode`; `backup` names a branch
    /// created at the commit the branch moved from, before anything moves.
    Reset {
        target: CommitHash,
        mode: ResetMode,
        backup: Option<String>,
        branch: Option<String>,
    },
    /// Replays the commits of `rebase` as its todo says, through a
    /// controlled helper that hands Git the verified todo and the messages; a
    /// step that stops, on a conflict or for an Edit, is left to the operation
    /// strip. `branch` names what is rebased, `None` while HEAD is detached.
    RebaseTodo {
        rebase: InteractiveRebase,
        branch: Option<String>,
    },
    /// Starts a bisect with `bad` marked bad — `None` for `HEAD` — and `good`
    /// marked good; the terms are commit ids Git resolves again.
    BisectStart {
        bad: Option<CommitHash>,
        good: Vec<CommitHash>,
    },
    /// Marks `oids` in the bisect in progress; the outcome says whether Git
    /// found the first bad commit, or cannot.
    BisectMark {
        mark: Mark,
        oids: Vec<CommitHash>,
    },
    /// Settles each unmerged path with `side`'s version — deleting the paths
    /// that side has no version of — and stages the result.
    TakeSide {
        paths: Vec<GitPath>,
        side: Side,
    },
    /// Writes the edited result of one conflicted file and stages it; refused
    /// when the file on disk is no longer `expected`.
    SaveResolution {
        path: GitPath,
        bytes: Vec<u8>,
        expected: Vec<u8>,
    },
    /// Runs the user's configured merge tool on one file; the repository says
    /// what it did.
    Mergetool {
        path: GitPath,
        gui: bool,
    },
}

/// What Git did with a ref job, as the status bar tells it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefOutcome {
    /// The sentence saying what happened.
    pub message: String,
    /// Something the user should read although the operation went through,
    /// such as a stash that could not be put back.
    pub warning: Option<String>,
    /// What deleting several refs did to each.
    pub deleted: Option<Vec<Deletion>>,
}

impl RefOutcome {
    /// An operation that went as planned.
    pub fn done(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            warning: None,
            deleted: None,
        }
    }

    /// A batch of deletions: the sentence says what went and what stayed, and
    /// the banner carries what Git said about the ones that stayed.
    pub fn deletions(deleted: Vec<Deletion>, what: &str) -> Self {
        let (message, warning) = deletion_report(&deleted, what);
        Self {
            message: message.unwrap_or_else(|| "Nothing to delete.".to_string()),
            warning,
            deleted: Some(deleted),
        }
    }
}

/// A text field of a dialog, for its focus and its keys.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefField {
    Name,
    /// The message of a new tag.
    Message,
}

/// The target as the switch dialog and the notice name it.
pub fn switch_label(target: &SwitchTarget) -> String {
    match target {
        SwitchTarget::Branch(name) => name.clone(),
        SwitchTarget::RemoteBranch { remote, name } => format!("{remote}/{name}"),
        SwitchTarget::Tag(name) => format!("{name} (detached)"),
        SwitchTarget::Commit(oid) => format!("{} (detached)", oid.short()),
    }
}

/// The start of a new branch as the notice names it: `HEAD`, a short id, or
/// the short name of the ref.
pub fn start_label(start: &Start) -> String {
    match start {
        Start::Head => "HEAD".to_string(),
        Start::Commit(oid) => oid.short().to_string(),
        Start::Ref(full) => full
            .strip_prefix("refs/heads/")
            .or_else(|| full.strip_prefix("refs/remotes/"))
            .or_else(|| full.strip_prefix("refs/tags/"))
            .unwrap_or(full)
            .to_string(),
    }
}

/// Why a name cannot be a branch or a tag, in a sentence the dialog shows.
pub fn name_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("Enter a name.".to_string());
    }
    if name.starts_with('-') {
        return Some("A name cannot start with a dash.".to_string());
    }
    if let Some(character) = name
        .chars()
        .find(|character| character.is_control() || character.is_whitespace())
    {
        return Some(format!("A name cannot contain {:?}.", character));
    }
    for forbidden in ["..", "@{", "//"] {
        if name.contains(forbidden) {
            return Some(format!("A name cannot contain {forbidden:?}."));
        }
    }
    for forbidden in ['~', '^', ':', '?', '*', '[', '\\'] {
        if name.contains(forbidden) {
            return Some(format!("A name cannot contain {forbidden:?}."));
        }
    }
    if name == "@" {
        return Some("@ alone is not a name.".to_string());
    }
    if name.ends_with('/') || name.ends_with('.') {
        return Some("A name cannot end with a slash or a dot.".to_string());
    }
    if name.split('/').any(|component| {
        component.is_empty() || component.starts_with('.') || component.ends_with(".lock")
    }) {
        return Some("No part of a name may start with a dot or end with .lock.".to_string());
    }
    None
}

/// The folders one step below what was typed, among the names that exist:
/// typing `fea` offers `feature/`, typing `feature/a` offers `feature/auth/`.
/// A folder is offered once, in alphabetical order; nothing when the typed
/// name already has the folder or names a whole branch.
pub fn folder_suggestions(typed: &str, names: &[&str]) -> Vec<String> {
    let (head, partial) = typed.rsplit_once('/').map_or(("", typed), |(head, _)| {
        let head = &typed[..=head.len()];
        (head, &typed[head.len()..])
    });
    let mut folders: Vec<String> = Vec::new();
    for name in names {
        let Some(rest) = name.strip_prefix(head) else {
            continue;
        };
        let Some((first, _)) = rest.split_once('/') else {
            continue;
        };
        if !first.starts_with(partial) {
            continue;
        }
        let folder = format!("{head}{first}/");
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders.sort();
    folders
}

/// Whether `upstream` reads as a remote branch, `origin/main`: a remote, a
/// slash, and a branch after it.
pub fn upstream_problem(upstream: &str) -> Option<String> {
    let Some((remote, branch)) = upstream.split_once('/') else {
        return Some("Name the remote branch as remote/branch, e.g. origin/main.".to_string());
    };
    if remote.is_empty() || branch.is_empty() {
        return Some("Name the remote branch as remote/branch, e.g. origin/main.".to_string());
    }
    name_problem(upstream).or_else(|| {
        (remote == "heads" || remote == "tags" || remote == "remotes")
            .then(|| format!("origin/branch names a remote branch; {upstream} does not."))
    })
}

/// The target a double click on the ref `full_ref` switches to: a local
/// branch, a remote branch or a tag; `None` for anything else.
pub fn switch_target(full_ref: &str) -> Option<SwitchTarget> {
    if let Some(name) = full_ref.strip_prefix("refs/heads/") {
        return Some(SwitchTarget::Branch(name.to_string()));
    }
    if let Some(rest) = full_ref.strip_prefix("refs/remotes/") {
        let (remote, name) = rest.split_once('/')?;
        return Some(SwitchTarget::RemoteBranch {
            remote: remote.to_string(),
            name: name.to_string(),
        });
    }
    full_ref
        .strip_prefix("refs/tags/")
        .map(|name| SwitchTarget::Tag(name.to_string()))
}

/// The upstream state of a branch as the toolbar words it. No upstream, a
/// gone upstream and an unknown one each read differently; none is a zero.
pub fn track_text(track: Track) -> &'static str {
    match track {
        Track::None => "no upstream",
        Track::UpToDate => "up to date",
        Track::Ahead(_) => "ahead",
        Track::Behind(_) => "behind",
        Track::Diverged { .. } => "diverged",
        Track::Gone => "upstream gone",
    }
}

/// The counts of a branch against its upstream as one short label, `↑2 ↓1`;
/// nothing when there is nothing to push or pull.
pub fn count_text(track: Track) -> Option<String> {
    let (ahead, behind) = match track {
        Track::Ahead(ahead) => (ahead, 0),
        Track::Behind(behind) => (0, behind),
        Track::Diverged { ahead, behind } => (ahead, behind),
        Track::None | Track::UpToDate | Track::Gone => return None,
    };
    let mut text = String::new();
    if ahead > 0 {
        text.push_str(&format!("\u{2191}{ahead}"));
    }
    if behind > 0 {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&format!("\u{2193}{behind}"));
    }
    Some(text)
}

/// What deleting several refs did, as a notice for what went and a failure
/// line for what stayed, in Git's own words.
pub fn deletion_report(deleted: &[Deletion], what: &str) -> (Option<String>, Option<String>) {
    let gone: Vec<&str> = deleted
        .iter()
        .filter(|deletion| deletion.result.is_ok())
        .map(|deletion| deletion.name.as_str())
        .collect();
    let kept: Vec<String> = deleted
        .iter()
        .filter_map(|deletion| {
            deletion.result.as_ref().err().map(|reason| {
                format!(
                    "{}: {}",
                    deletion.name,
                    first_line(reason).trim_end_matches('.')
                )
            })
        })
        .collect();
    let notice = (!gone.is_empty()).then(|| {
        if gone.len() == 1 {
            format!("Deleted {} {}.", gone[0], what)
        } else {
            format!("Deleted {} {}{}.", gone.len(), what, plural(gone.len()))
        }
    });
    let failure = (!kept.is_empty()).then(|| format!("Not deleted \u{2014} {}.", kept.join(" ")));
    (notice, failure)
}

/// The first line of a message, without Git's `error:` prefix and its final
/// full stop; what a sentence that goes on to say where quotes.
pub fn first_sentence(message: &str) -> String {
    first_line(message)
}

/// The first line of a message, without Git's `error:` prefix.
fn first_line(message: &str) -> String {
    message
        .lines()
        .next()
        .unwrap_or("")
        .trim_start_matches("error:")
        .trim()
        .to_string()
}

impl RefDialog {
    /// The job the dialog's answers describe, or why there is none yet: a
    /// name that cannot be one, or nothing to switch to. [`Self::TagDetails`]
    /// asks for nothing; its buttons queue their own jobs.
    pub fn job(&self) -> Option<Result<RefJob, String>> {
        match self {
            Self::Switch { target, choice, .. } => Some(Ok(RefJob::Switch {
                target: target.clone(),
                changes: *choice,
            })),
            Self::NewBranch {
                start, name, track, ..
            } => {
                let name = name.text();
                Some(match name_problem(name) {
                    Some(problem) => Err(problem),
                    None => Ok(RefJob::CreateBranch {
                        name: name.to_string(),
                        start: start.clone(),
                        track: *track,
                    }),
                })
            }
            Self::RenameBranch { old, name, .. } => {
                let name = name.text();
                Some(match name_problem(name) {
                    Some(problem) => Err(problem),
                    None if name == old => Err("That is its name already.".to_string()),
                    None => Ok(RefJob::RenameBranch {
                        old: old.clone(),
                        new: name.to_string(),
                    }),
                })
            }
            Self::DeleteBranches { names, which, .. } => Some(Ok(RefJob::DeleteBranches {
                names: names.clone(),
                which: *which,
            })),
            Self::DeleteTags { names, .. } => Some(Ok(RefJob::DeleteTags {
                names: names.clone(),
            })),
            Self::NewTag {
                target,
                name,
                message,
                ..
            } => {
                let name = name.text();
                Some(match name_problem(name) {
                    Some(problem) => Err(problem),
                    None => Ok(RefJob::CreateTag {
                        name: name.to_string(),
                        target: target.clone(),
                        message: Some(message.text().trim().to_string())
                            .filter(|message| !message.is_empty()),
                    }),
                })
            }
            Self::SetUpstream { branch, name, .. } => {
                let upstream = name.text();
                Some(match upstream_problem(upstream) {
                    Some(problem) => Err(problem),
                    None => Ok(RefJob::SetUpstream {
                        branch: branch.clone(),
                        upstream: upstream.to_string(),
                    }),
                })
            }
            Self::TagDetails { .. } => None,
            Self::StashSave {
                message,
                untracked,
                keep_index,
                staged_only,
                paths,
                ..
            } => Some(match (*staged_only && *keep_index, paths.as_deref()) {
                (true, _) => Err(STASH_OPTIONS_CLASH.to_string()),
                (_, Some(&[])) => Err("No files chosen.".to_string()),
                (_, paths) => Ok(RefJob::StashSave {
                    message: Some(message.text().trim().to_string())
                        .filter(|message| !message.is_empty()),
                    untracked: *untracked,
                    keep_index: *keep_index,
                    staged_only: *staged_only,
                    paths: paths.map(|paths| paths.to_vec()),
                }),
            }),
            Self::StashRename { oid, message, .. } => {
                let message = message.text().trim().to_string();
                Some(if message.is_empty() {
                    Err("Say what the stash holds.".to_string())
                } else {
                    Ok(RefJob::StashRename {
                        oid: oid.clone(),
                        message,
                    })
                })
            }
            Self::DeleteStashes { oids, .. } => Some(Ok(RefJob::StashDrop { oids: oids.clone() })),
            Self::Merge(draft) => Some(draft.job()),
            Self::Rebase(draft) => Some(draft.job()),
            Self::Pick(draft) => Some(draft.job()),
            Self::Reset(draft) => Some(draft.job()),
            Self::RebaseTodo(draft) => Some(draft.job().map(|rebase| RefJob::RebaseTodo {
                rebase,
                branch: draft.branch.clone(),
            })),
        }
    }

    /// The sentence saying why the last answer was refused, when one was.
    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Switch { error, .. }
            | Self::NewBranch { error, .. }
            | Self::RenameBranch { error, .. }
            | Self::DeleteBranches { error, .. }
            | Self::DeleteTags { error, .. }
            | Self::NewTag { error, .. }
            | Self::SetUpstream { error, .. }
            | Self::StashSave { error, .. }
            | Self::StashRename { error, .. }
            | Self::DeleteStashes { error, .. } => error.as_deref(),
            Self::Merge(draft) => draft.error.as_deref(),
            Self::Rebase(draft) => draft.error.as_deref(),
            Self::Pick(draft) => draft.error.as_deref(),
            Self::Reset(draft) => draft.error.as_deref(),
            Self::RebaseTodo(draft) => draft.error.as_deref(),
            Self::TagDetails { details, .. } => match details {
                Some(Err(error)) => Some(error),
                _ => None,
            },
        }
    }

    /// Records why Git refused the last answer.
    pub fn set_error(&mut self, error: Option<String>) {
        match self {
            Self::Switch { error: at, .. }
            | Self::NewBranch { error: at, .. }
            | Self::RenameBranch { error: at, .. }
            | Self::DeleteBranches { error: at, .. }
            | Self::DeleteTags { error: at, .. }
            | Self::NewTag { error: at, .. }
            | Self::SetUpstream { error: at, .. }
            | Self::StashSave { error: at, .. }
            | Self::StashRename { error: at, .. }
            | Self::DeleteStashes { error: at, .. } => *at = error,
            Self::Merge(draft) => draft.error = error,
            Self::Rebase(draft) => draft.error = error,
            Self::Pick(draft) => draft.error = error,
            Self::Reset(draft) => draft.error = error,
            Self::RebaseTodo(draft) => draft.set_error(error),
            Self::TagDetails { details, .. } => {
                if let Some(error) = error {
                    *details = Some(Err(error));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_input::Key;

    const OID: &str = "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d";

    fn oid() -> CommitHash {
        CommitHash(OID.to_string())
    }

    fn typed(text: &str) -> TextInput {
        let mut input = TextInput::default();
        input.set_text(text);
        input
    }

    fn new_branch(name: &str) -> RefDialog {
        RefDialog::NewBranch {
            start: Start::Head,
            start_label: "main".to_string(),
            name: typed(name),
            can_track: false,
            track: false,
            error: None,
        }
    }

    fn deletion(name: &str, result: Result<(), String>) -> Deletion {
        Deletion {
            name: name.to_string(),
            result,
        }
    }

    #[test]
    fn names_git_refuses_are_caught_while_typing() {
        assert_eq!(name_problem(""), Some("Enter a name.".to_string()));
        assert_eq!(
            name_problem("-x"),
            Some("A name cannot start with a dash.".to_string())
        );
        assert_eq!(
            name_problem("a b"),
            Some("A name cannot contain ' '.".to_string())
        );
        assert_eq!(
            name_problem("a..b"),
            Some("A name cannot contain \"..\".".to_string())
        );
        assert_eq!(
            name_problem("a@{b"),
            Some("A name cannot contain \"@{\".".to_string())
        );
        assert_eq!(
            name_problem("feature//x"),
            Some("A name cannot contain \"//\".".to_string())
        );
        assert_eq!(
            name_problem("a\\b"),
            Some("A name cannot contain '\\\\'.".to_string())
        );
        assert_eq!(
            name_problem("@"),
            Some("@ alone is not a name.".to_string())
        );
        assert_eq!(
            name_problem("feature/"),
            Some("A name cannot end with a slash or a dot.".to_string())
        );
        assert_eq!(
            name_problem("v1."),
            Some("A name cannot end with a slash or a dot.".to_string())
        );
        assert_eq!(
            name_problem("feature/.x"),
            Some("No part of a name may start with a dot or end with .lock.".to_string())
        );
        assert_eq!(
            name_problem("feature/x.lock"),
            Some("No part of a name may start with a dot or end with .lock.".to_string())
        );
        assert_eq!(name_problem("feature/x"), None);
        assert_eq!(name_problem("v1.2.3-rc1"), None);
        assert_eq!(name_problem("release/2026/Q1"), None);
        assert_eq!(name_problem("\u{4e2d}\u{6587}"), None);
    }

    #[test]
    fn folders_come_one_step_below_what_was_typed() {
        let names = [
            "feature/auth/login",
            "feature/auth/logout",
            "feature/api",
            "main",
            "fix/typo",
        ];
        assert_eq!(folder_suggestions("fea", &names), ["feature/"]);
        assert_eq!(folder_suggestions("feature/a", &names), ["feature/auth/"]);
        // Only folders are offered: `feature/api` is a whole branch, and Git
        // refuses a ref below another one.
        assert_eq!(folder_suggestions("feature/", &names), ["feature/auth/"]);
        // The whole of a branch's folder is not offered again, and a name that
        // is already a whole branch offers nothing above it; a folder typed
        // without its slash is offered with it.
        assert_eq!(
            folder_suggestions("feature/auth", &names),
            ["feature/auth/"]
        );
        assert_eq!(
            folder_suggestions("feature/auth/", &names),
            Vec::<String>::new()
        );
        assert_eq!(
            folder_suggestions("feature/auth/login", &names),
            Vec::<String>::new()
        );
        assert_eq!(folder_suggestions("x", &names), Vec::<String>::new());
        assert_eq!(folder_suggestions("", &names), ["feature/", "fix/"]);
        // Case matters: a folder is offered as it is spelled.
        assert_eq!(folder_suggestions("Fea", &names), Vec::<String>::new());
    }

    #[test]
    fn an_upstream_is_a_remote_and_a_branch() {
        assert_eq!(upstream_problem("origin/main"), None);
        assert_eq!(upstream_problem("upstream/feature/x"), None);
        assert!(upstream_problem("main").is_some());
        assert!(upstream_problem("origin/").is_some());
        assert!(upstream_problem("").is_some());
        assert!(upstream_problem("origin/a b").is_some());
        assert!(upstream_problem("heads/main").is_some());
    }

    #[test]
    fn a_full_ref_becomes_the_thing_to_switch_to() {
        assert_eq!(
            switch_target("refs/heads/feature/x"),
            Some(SwitchTarget::Branch("feature/x".to_string()))
        );
        assert_eq!(
            switch_target("refs/remotes/origin/main"),
            Some(SwitchTarget::RemoteBranch {
                remote: "origin".to_string(),
                name: "main".to_string()
            })
        );
        assert_eq!(
            switch_target("refs/tags/v1"),
            Some(SwitchTarget::Tag("v1".to_string()))
        );
        assert_eq!(switch_target("refs/stash"), None);
        assert_eq!(switch_target("refs/remotes/origin"), None);
    }

    #[test]
    fn the_toolbar_never_reads_an_unknown_state_as_zero() {
        assert_eq!(track_text(Track::None), "no upstream");
        assert_eq!(track_text(Track::UpToDate), "up to date");
        assert_eq!(track_text(Track::Gone), "upstream gone");
        assert_eq!(track_text(Track::Ahead(2)), "ahead");
        assert_eq!(track_text(Track::Behind(3)), "behind");
        assert_eq!(
            track_text(Track::Diverged {
                ahead: 1,
                behind: 2
            }),
            "diverged"
        );
    }

    #[test]
    fn counts_read_as_arrows_and_nothing_when_there_is_nothing_to_move() {
        assert_eq!(count_text(Track::None), None);
        assert_eq!(count_text(Track::UpToDate), None);
        assert_eq!(count_text(Track::Gone), None);
        assert_eq!(count_text(Track::Ahead(2)).as_deref(), Some("\u{2191}2"));
        assert_eq!(count_text(Track::Behind(1)).as_deref(), Some("\u{2193}1"));
        assert_eq!(
            count_text(Track::Diverged {
                ahead: 3,
                behind: 4
            })
            .as_deref(),
            Some("\u{2191}3 \u{2193}4")
        );
    }

    #[test]
    fn a_deletion_report_names_what_went_and_what_stayed() {
        let deleted = [
            deletion("merged", Ok(())),
            deletion(
                "wip",
                Err("error: The branch 'wip' is not fully merged.\n".to_string()),
            ),
        ];
        let (notice, failure) = deletion_report(&deleted, "branch");
        assert_eq!(notice.as_deref(), Some("Deleted merged branch."));
        assert_eq!(
            failure.as_deref(),
            Some("Not deleted \u{2014} wip: The branch 'wip' is not fully merged.")
        );
        let all = [deletion("a", Ok(())), deletion("b", Ok(()))];
        let (notice, failure) = deletion_report(&all, "tag");
        assert_eq!(notice.as_deref(), Some("Deleted 2 tags."));
        assert_eq!(failure, None);
        let none = [deletion("a", Err("nope".to_string()))];
        let (notice, failure) = deletion_report(&none, "tag");
        assert_eq!(notice, None);
        assert_eq!(failure.as_deref(), Some("Not deleted \u{2014} a: nope."));
        assert_eq!(deletion_report(&[], "tag"), (None, None));
    }

    #[test]
    fn a_new_branch_dialog_becomes_a_job_once_its_name_is_one() {
        let dialog = new_branch("feature/x");
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::CreateBranch {
                name: "feature/x".to_string(),
                start: Start::Head,
                track: false
            }))
        );
        let dialog = new_branch("feature/");
        assert_eq!(
            dialog.job(),
            Some(Err("A name cannot end with a slash or a dot.".to_string()))
        );
        let mut dialog = new_branch("");
        assert_eq!(dialog.job(), Some(Err("Enter a name.".to_string())));
        let RefDialog::NewBranch { name, .. } = &mut dialog else {
            unreachable!()
        };
        name.key(Key::Char('x'));
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::CreateBranch {
                name: "x".to_string(),
                start: Start::Head,
                track: false
            }))
        );
    }

    #[test]
    fn a_rename_needs_another_name() {
        let dialog = RefDialog::RenameBranch {
            old: "main".to_string(),
            name: typed("main"),
            error: None,
        };
        assert_eq!(
            dialog.job(),
            Some(Err("That is its name already.".to_string()))
        );
        let dialog = RefDialog::RenameBranch {
            old: "main".to_string(),
            name: typed("master"),
            error: None,
        };
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::RenameBranch {
                old: "main".to_string(),
                new: "master".to_string()
            }))
        );
    }

    #[test]
    fn a_tag_is_annotated_only_with_a_message() {
        let dialog = RefDialog::NewTag {
            target: oid(),
            target_label: "ab12cd".to_string(),
            name: typed("v1"),
            message: typed("  "),
            error: None,
        };
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::CreateTag {
                name: "v1".to_string(),
                target: oid(),
                message: None
            }))
        );
        let dialog = RefDialog::NewTag {
            target: oid(),
            target_label: "ab12cd".to_string(),
            name: typed("v1"),
            message: typed("Release 1"),
            error: None,
        };
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::CreateTag {
                name: "v1".to_string(),
                target: oid(),
                message: Some("Release 1".to_string())
            }))
        );
    }

    #[test]
    fn tag_details_ask_for_nothing_until_git_has_answered() {
        let mut dialog = RefDialog::TagDetails {
            name: "v1".to_string(),
            details: None,
        };
        assert_eq!(dialog.job(), None);
        assert_eq!(dialog.error(), None);
        dialog.set_error(Some("No such tag.".to_string()));
        assert_eq!(dialog.error(), Some("No such tag."));
        let dialog = RefDialog::TagDetails {
            name: "v1".to_string(),
            details: Some(Ok(TagDetails {
                name: "v1".to_string(),
                full_ref: "refs/tags/v1".to_string(),
                target: oid(),
                annotated: false,
                tagger: None,
                date: None,
                message: String::new(),
            })),
        };
        assert_eq!(dialog.error(), None);
    }

    #[test]
    fn an_upstream_dialog_checks_the_remote_branch_before_git_sees_it() {
        let dialog = RefDialog::SetUpstream {
            branch: "x".to_string(),
            name: typed("main"),
            error: None,
        };
        assert!(matches!(dialog.job(), Some(Err(_))));
        let dialog = RefDialog::SetUpstream {
            branch: "x".to_string(),
            name: typed("origin/main"),
            error: None,
        };
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::SetUpstream {
                branch: "x".to_string(),
                upstream: "origin/main".to_string()
            }))
        );
    }

    #[test]
    fn a_switch_dialog_becomes_the_job_with_the_chosen_changes() {
        let dialog = RefDialog::Switch {
            target: SwitchTarget::Branch("x".to_string()),
            label: "x".to_string(),
            changes: 3,
            choice: Changes::Stash,
            error: None,
        };
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::Switch {
                target: SwitchTarget::Branch("x".to_string()),
                changes: Changes::Stash
            }))
        );
    }

    #[test]
    fn an_error_set_on_a_dialog_is_read_back_and_cleared() {
        let mut dialog = new_branch("x");
        assert_eq!(dialog.error(), None);
        dialog.set_error(Some("Taken.".to_string()));
        assert_eq!(dialog.error(), Some("Taken."));
        dialog.set_error(None);
        assert_eq!(dialog.error(), None);
    }

    fn stash_save(
        message: &str,
        untracked: bool,
        keep_index: bool,
        staged_only: bool,
        paths: Option<Vec<GitPath>>,
    ) -> RefDialog {
        RefDialog::StashSave {
            message: typed(message),
            untracked,
            keep_index,
            staged_only,
            paths,
            error: None,
        }
    }

    #[test]
    fn a_stash_save_becomes_a_job_with_its_options_and_a_trimmed_message() {
        let paths = Some(vec![GitPath::from_bytes("a.txt".as_bytes())]);
        let dialog = stash_save("  WIP: parser  ", true, false, false, paths.clone());
        assert_eq!(
            dialog.job(),
            Some(Ok(RefJob::StashSave {
                message: Some("WIP: parser".to_string()),
                untracked: true,
                keep_index: false,
                staged_only: false,
                paths,
            }))
        );
        let whole = stash_save("", false, true, false, None);
        assert_eq!(
            whole.job(),
            Some(Ok(RefJob::StashSave {
                message: None,
                untracked: false,
                keep_index: true,
                staged_only: false,
                paths: None,
            }))
        );
    }

    #[test]
    fn a_stash_save_refuses_what_git_would_refuse_before_it_runs() {
        let clash = stash_save("", false, true, true, None);
        assert_eq!(clash.job(), Some(Err(STASH_OPTIONS_CLASH.to_string())));
        let nothing = stash_save("", false, false, false, Some(Vec::new()));
        assert_eq!(nothing.job(), Some(Err("No files chosen.".to_string())));
    }

    #[test]
    fn a_stash_rename_needs_a_message_and_a_deletion_drops_every_oid() {
        let rename = RefDialog::StashRename {
            oid: oid(),
            label: "stash@{1}".to_string(),
            message: typed("   "),
            error: None,
        };
        assert_eq!(
            rename.job(),
            Some(Err("Say what the stash holds.".to_string()))
        );
        let RefDialog::StashRename {
            oid: entry,
            label,
            error,
            ..
        } = rename
        else {
            unreachable!("built above")
        };
        let rename = RefDialog::StashRename {
            oid: entry,
            label,
            error,
            message: typed(" lexer fix "),
        };
        assert_eq!(
            rename.job(),
            Some(Ok(RefJob::StashRename {
                oid: oid(),
                message: "lexer fix".to_string(),
            }))
        );
        let deletion = RefDialog::DeleteStashes {
            labels: vec!["stash@{0}: On main: a".to_string()],
            oids: vec![oid()],
            error: None,
        };
        assert_eq!(
            deletion.job(),
            Some(Ok(RefJob::StashDrop { oids: vec![oid()] }))
        );
    }

    #[test]
    fn stash_dialogs_keep_their_errors_like_the_others() {
        let mut save = stash_save("", false, false, false, None);
        assert_eq!(save.error(), None);
        save.set_error(Some("Git refused.".to_string()));
        assert_eq!(save.error(), Some("Git refused."));
        let mut rename = RefDialog::StashRename {
            oid: oid(),
            label: "stash@{0}".to_string(),
            message: typed("x"),
            error: None,
        };
        rename.set_error(Some("No.".to_string()));
        assert_eq!(rename.error(), Some("No."));
        let mut deletion = RefDialog::DeleteStashes {
            labels: Vec::new(),
            oids: vec![oid()],
            error: Some("Gone.".to_string()),
        };
        assert_eq!(deletion.error(), Some("Gone."));
        deletion.set_error(None);
        assert_eq!(deletion.error(), None);
    }
}
