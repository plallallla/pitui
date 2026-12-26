//! The merge and the rebase dialogs as plain data: the direction named
//! first, the strategy and the switches, what Git predicts for the request,
//! and the sentences the results read as. Nothing here runs Git; the
//! prediction is read by [`crate::git_io`] and lands through
//! [`crate::state::Session`], and the answer is a [`RefJob`] like every
//! other ref operation.
//!
//! A merge is asked about its source by name, and Git resolves the name; the
//! prediction is read for exactly that name, so a name typed after the
//! prediction landed makes the prediction stale and the Merge button waits
//! for another one. That is the promise of the dialog: what it predicts is
//! what it then asks Git to do.

use pitui_git::desktop::merge_ops::{
    MergeMode, MergeOutcome, MergePreview, MergeReport, MergeRequest, Preview, RebaseOutcome,
    RebasePreview, RebaseReport, RebaseRequest,
};
use pitui_git::desktop::sync_ops::Autostash;

use crate::ref_actions::{RefJob, RefOutcome};
use crate::state::plural;
use crate::text_input::TextInput;

/// Why the Merge button waits although the dialog is complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeBlock {
    /// HEAD is detached: there is no branch to merge into.
    Detached,
    /// No source is named.
    NoSource,
    /// The source changed since Git predicted the outcome.
    Stale,
    /// Git is reading the prediction.
    Reading,
    /// Git could not resolve the source.
    Unknown(String),
}

/// A switch of the merge dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MergeOption {
    Autostash,
    AllowUnrelated,
}

/// A switch of the rebase dialog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RebaseOption {
    Autostash,
    UpdateRefs,
}

/// What the merge dialog asks: whether a merge commit is made, whether Git
/// may fast-forward, and what lands in the working tree.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeDraft {
    /// The branch merged into, short; `None` while HEAD is detached.
    pub branch: Option<String>,
    /// The branch or commit merged, as typed.
    pub source: TextInput,
    pub mode: MergeMode,
    /// The merge commit's message; Git's own when empty.
    pub message: TextInput,
    pub allow_unrelated: bool,
    pub autostash: bool,
    /// Tracked paths with changes, staged or not; what an autostash would
    /// put away.
    pub changes: usize,
    /// What Git predicted for [`Self::previewed`]; `Err` when Git could not
    /// say, with its words.
    pub preview: Option<Result<MergePreview, String>>,
    /// The source the prediction was read for, trimmed; another source makes
    /// the prediction stale.
    pub previewed: Option<String>,
    /// Why Git refused the last answer, when it did.
    pub error: Option<String>,
}

impl MergeDraft {
    /// The dialog as it opens: a merge commit, Git's message, nothing stashed,
    /// nothing predicted yet.
    pub fn new(branch: Option<String>, source: Option<String>, changes: usize) -> Self {
        Self {
            branch,
            source: typed(source.as_deref().unwrap_or_default()),
            mode: MergeMode::MergeCommit,
            message: TextInput::default(),
            allow_unrelated: false,
            autostash: false,
            changes,
            preview: None,
            previewed: None,
            error: None,
        }
    }

    /// The direction, named first: `Merge topic into main`.
    pub fn title(&self) -> String {
        format!(
            "Merge {} into {}",
            if self.source_name().is_empty() {
                "\u{2026}"
            } else {
                self.source_name()
            },
            self.branch.as_deref().unwrap_or("HEAD")
        )
    }

    /// The source as the dialog names it: typed, trimmed.
    pub fn source_name(&self) -> &str {
        self.source.text().trim()
    }

    /// Whether the prediction on screen is for the source typed now.
    pub fn stale(&self) -> bool {
        self.previewed.as_deref() != Some(self.source_name())
    }

    /// Why Merge waits; `None` when it can run.
    pub fn blocked(&self) -> Option<MergeBlock> {
        if self.branch.is_none() {
            return Some(MergeBlock::Detached);
        }
        if self.source_name().is_empty() {
            return Some(MergeBlock::NoSource);
        }
        if self.stale() {
            return Some(MergeBlock::Stale);
        }
        match &self.preview {
            None => Some(MergeBlock::Reading),
            Some(Err(reason)) => Some(MergeBlock::Unknown(reason.clone())),
            Some(Ok(_)) => None,
        }
    }

    /// What is asked of Git, as typed.
    pub fn request(&self) -> MergeRequest {
        MergeRequest {
            source: self.source_name().to_string(),
            mode: self.mode,
            message: Some(self.message.text().trim().to_string())
                .filter(|message| !message.is_empty()),
            allow_unrelated: self.allow_unrelated,
            autostash: self.autostash,
        }
    }

    /// The job the answer becomes; `Err` with the sentence saying why it
    /// cannot, which the dialog shows in place of a refusal.
    pub fn job(&self) -> Result<RefJob, String> {
        match self.blocked() {
            Some(MergeBlock::Detached) => {
                Err("HEAD is detached; check out a branch to merge into.".to_string())
            }
            Some(MergeBlock::NoSource) => Err("Name a branch or commit to merge.".to_string()),
            Some(MergeBlock::Stale) | Some(MergeBlock::Reading) => {
                Err("Check the merge before running it.".to_string())
            }
            Some(MergeBlock::Unknown(reason)) => Err(reason),
            None => Ok(RefJob::Merge {
                request: self.request(),
                source: self.source_name().to_string(),
                branch: self.branch.clone().unwrap_or_default(),
            }),
        }
    }

    /// What happens to the local changes, in one sentence.
    pub fn changes_text(&self) -> String {
        changes_text(self.changes, self.autostash)
    }

    /// What Git predicts, in lines: how the two branches relate, then what
    /// the merge would do, then the conflicts it would stop on.
    pub fn preview_lines(&self) -> Vec<String> {
        let Some(Ok(preview)) = &self.preview else {
            return Vec::new();
        };
        let branch = self.branch.as_deref().unwrap_or("HEAD");
        let ahead = format!(
            "{} is {} ahead of and {} behind {}.",
            preview.source, preview.ahead, preview.behind, branch
        );
        let mut lines = vec![ahead];
        let prediction = match &preview.preview {
            Preview::FastForward { to } => {
                format!("{} can fast-forward to {}.", branch, to.short())
            }
            Preview::Merge { conflicts } if conflicts.is_empty() => {
                "A merge commit would be made; no conflicts predicted.".to_string()
            }
            Preview::Merge { conflicts } => format!(
                "Conflicts predicted in {} file{}: {}.",
                conflicts.len(),
                plural(conflicts.len()),
                conflicts
                    .iter()
                    .map(|path| path.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Preview::Unrelated => {
                "The two histories share no commit; tick \u{201c}Allow unrelated histories\u{201d} to merge anyway.".to_string()
            }
            Preview::UpToDate => format!(
                "{} is already contained in {}; nothing to merge.",
                preview.source, branch
            ),
        };
        lines.push(prediction);
        if let Some(reason) = &preview.unknown {
            lines.push(format!("Git could not predict everything: {reason}"));
        }
        lines
    }
}

/// A field holding `text`, the caret at its end.
fn typed(text: &str) -> TextInput {
    let mut input = TextInput::default();
    input.set_text(text);
    input
}

/// What the rebase dialog asks: where the branch moves to, and whether the
/// branches depending on it move with it.
#[derive(Clone, Debug, PartialEq)]
pub struct RebaseDraft {
    /// The branch rebased, short; `HEAD` while detached.
    pub branch: String,
    /// The commit, branch or tag rebased onto, as typed.
    pub onto: TextInput,
    /// Whether the branch is detached: the result lands on `HEAD` and no
    /// branch moves.
    pub detached: bool,
    pub autostash: bool,
    pub update_refs: bool,
    pub changes: usize,
    /// What Git predicted for [`Self::previewed`]; `Err` when Git could not
    /// say, with its words.
    pub preview: Option<Result<RebasePreview, String>>,
    pub previewed: Option<String>,
    pub error: Option<String>,
}

impl RebaseDraft {
    pub fn new(branch: Option<String>, onto: Option<String>, changes: usize) -> Self {
        let detached = branch.is_none();
        Self {
            branch: branch.unwrap_or_else(|| "HEAD".to_string()),
            onto: typed(onto.as_deref().unwrap_or_default()),
            detached,
            autostash: false,
            update_refs: false,
            changes,
            preview: None,
            previewed: None,
            error: None,
        }
    }

    /// The direction, named first: `Rebase main onto topic`.
    pub fn title(&self) -> String {
        format!(
            "Rebase {} onto {}",
            self.branch,
            if self.onto_name().is_empty() {
                "\u{2026}"
            } else {
                self.onto_name()
            }
        )
    }

    pub fn onto_name(&self) -> &str {
        self.onto.text().trim()
    }

    pub fn stale(&self) -> bool {
        self.previewed.as_deref() != Some(self.onto_name())
    }

    /// Why Rebase waits; `None` when it can run.
    pub fn blocked(&self) -> Option<MergeBlock> {
        if self.onto_name().is_empty() {
            return Some(MergeBlock::NoSource);
        }
        if self.stale() {
            return Some(MergeBlock::Stale);
        }
        match &self.preview {
            None => Some(MergeBlock::Reading),
            Some(Err(reason)) => Some(MergeBlock::Unknown(reason.clone())),
            Some(Ok(_)) => None,
        }
    }

    pub fn request(&self) -> RebaseRequest {
        RebaseRequest {
            onto: self.onto_name().to_string(),
            branch: (!self.detached).then(|| self.branch.clone()),
            autostash: self.autostash,
            update_refs: self.update_refs,
        }
    }

    /// The job the answer becomes; `Err` with the sentence saying why it
    /// cannot.
    pub fn job(&self) -> Result<RefJob, String> {
        match self.blocked() {
            Some(MergeBlock::NoSource) => {
                Err("Name a branch, tag or commit to rebase onto.".to_string())
            }
            Some(MergeBlock::Stale) | Some(MergeBlock::Reading) => {
                Err("Check the rebase before running it.".to_string())
            }
            Some(MergeBlock::Unknown(reason)) => Err(reason),
            Some(MergeBlock::Detached) => {
                Err("HEAD is detached; check out a branch to rebase.".to_string())
            }
            None => Ok(RefJob::Rebase {
                request: self.request(),
                onto: self.onto_name().to_string(),
                branch: self.branch.clone(),
            }),
        }
    }

    pub fn changes_text(&self) -> String {
        changes_text(self.changes, self.autostash)
    }

    /// What Git predicts, in lines: how many commits are replayed and which
    /// of them would conflict, or that nothing would move.
    pub fn preview_lines(&self) -> Vec<String> {
        let Some(Ok(preview)) = &self.preview else {
            return Vec::new();
        };
        if preview.up_to_date {
            return vec![format!(
                "{} is already up to date with {}; nothing to rebase.",
                preview.branch, preview.onto_short
            )];
        }
        let commits = preview.commits.len();
        let mut lines = vec![format!(
            "{} commit{} would be replayed onto {}.",
            commits,
            plural(commits),
            preview.onto_short
        )];
        for replay in &preview.commits {
            let line = if replay.conflicts.is_empty() {
                format!("{} {} applies cleanly.", replay.short, replay.subject)
            } else {
                format!(
                    "{} {} would conflict in {}.",
                    replay.short,
                    replay.subject,
                    replay
                        .conflicts
                        .iter()
                        .map(|path| path.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            lines.push(line);
            if let Some(reason) = &replay.unknown {
                lines.push(format!("Git could not predict everything: {reason}"));
            }
        }
        lines
    }
}

/// What happens to the local changes, in one sentence.
fn changes_text(changes: usize, autostash: bool) -> String {
    if changes == 0 {
        return "No local changes to put away.".to_string();
    }
    let changes = format!("{changes} local change{}", plural(changes));
    if autostash {
        format!("The {changes} are stashed first and put back afterwards.")
    } else {
        format!("The {changes} may be in the way; tick Autostash to stash them first.")
    }
}

/// The merge report as the notice and the banner say it: what became of the
/// branch, then what became of the stashed changes; a merge that stopped
/// leaves its conflicts to the operation strip, which says them.
pub fn merge_outcome(report: &MergeReport, source: &str, branch: &str) -> RefOutcome {
    let (message, warning) = match &report.outcome {
        MergeOutcome::FastForwarded { from, to } => (
            format!(
                "Fast-forwarded {branch} from {} to {}.",
                from.short(),
                to.short()
            ),
            None,
        ),
        MergeOutcome::Merged { oid } => (
            format!("Merged {source} into {branch} ({}).", oid.short()),
            None,
        ),
        MergeOutcome::NotCommitted => (
            format!(
                "Merged {source} into {branch} without committing; commit it from the message editor."
            ),
            None,
        ),
        MergeOutcome::Stopped { conflicts } => (
            format!(
                "The merge of {source} into {branch} stopped on {}.",
                conflicts_text(conflicts)
            ),
            Some(strip_text(conflicts)),
        ),
        MergeOutcome::Squashed { conflicts } => (
            format!(
                "Squashed {source} into the index of {branch}; commit it from the message editor."
            ),
            (!conflicts.is_empty()).then(|| strip_text(conflicts)),
        ),
        MergeOutcome::UpToDate => (
            format!("{source} is already up to date with {branch}."),
            None,
        ),
    };
    RefOutcome {
        message: with_autostash(message, &report.autostash),
        warning,
        deleted: None,
    }
}

/// The rebase report as the notice and the banner say it.
pub fn rebase_outcome(report: &RebaseReport, branch: &str, onto: &str) -> RefOutcome {
    let (message, warning) = match &report.outcome {
        RebaseOutcome::Finished { from, to, rebased } => (
            format!(
                "Rebased {branch} onto {onto}: {} commit{}, {} \u{2192} {}.",
                rebased,
                plural(*rebased),
                from.short(),
                to.short()
            ),
            None,
        ),
        RebaseOutcome::UpToDate => (format!("{branch} is already up to date with {onto}."), None),
        RebaseOutcome::Stopped { conflicts } => (
            format!(
                "The rebase of {branch} onto {onto} stopped on {}.",
                conflicts_text(conflicts)
            ),
            Some(strip_text(conflicts)),
        ),
    };
    RefOutcome {
        message: with_autostash(message, &report.autostash),
        warning,
        deleted: None,
    }
}

/// `1 file` or `3 files`, for a sentence that goes on to say where.
fn conflicts_text(conflicts: &[pitui_core::GitPath]) -> String {
    format!("{} conflict{}", conflicts.len(), plural(conflicts.len()))
}

/// Where the operation strip lists the conflicts.
fn strip_text(conflicts: &[pitui_core::GitPath]) -> String {
    format!(
        "Conflicts in {} file{}: {}. The operation strip lists them.",
        conflicts.len(),
        plural(conflicts.len()),
        conflicts
            .iter()
            .map(|path| path.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The sentence with what became of the stashed changes appended.
fn with_autostash(message: String, autostash: &Autostash) -> String {
    let extra = match autostash {
        Autostash::NotNeeded => None,
        Autostash::Applied => Some("The stashed changes are back in the working tree."),
        Autostash::Conflict => {
            Some("The stashed changes could not be put back; the entry stays in the stash list.")
        }
        Autostash::Kept => {
            Some("Git keeps the stashed changes until the operation is finished or aborted.")
        }
    };
    match extra {
        Some(extra) => format!("{message} {extra}"),
        None => message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(source: &str) -> MergeDraft {
        MergeDraft::new(Some("main".to_string()), Some(source.to_string()), 2)
    }

    fn preview(source: &str, preview: Preview) -> MergePreview {
        MergePreview {
            source: source.to_string(),
            preview,
            ahead: 2,
            behind: 1,
            unknown: None,
        }
    }

    #[test]
    fn the_title_names_the_direction_and_the_source_is_trimmed() {
        let draft = draft("  topic ");
        assert_eq!(draft.title(), "Merge topic into main");
        assert_eq!(draft.source_name(), "topic");
        assert_eq!(draft.request().source, "topic");
        assert_eq!(
            MergeDraft::new(None, None, 0).title(),
            "Merge \u{2026} into HEAD"
        );
    }

    #[test]
    fn merge_waits_for_a_prediction_of_the_source_typed_now() {
        let mut draft = draft("topic");
        assert_eq!(draft.blocked(), Some(MergeBlock::Stale));
        assert!(draft.job().unwrap_err().contains("Check the merge"));

        // A prediction for another source is no prediction.
        draft.preview = Some(Ok(preview("other", Preview::UpToDate)));
        assert_eq!(draft.blocked(), Some(MergeBlock::Stale));

        draft.previewed = Some("topic".to_string());
        draft.preview = None;
        assert_eq!(draft.blocked(), Some(MergeBlock::Reading));

        draft.preview = Some(Err("no such commit".to_string()));
        assert_eq!(
            draft.blocked(),
            Some(MergeBlock::Unknown("no such commit".to_string()))
        );

        draft.preview = Some(Ok(preview(
            "topic",
            Preview::Merge {
                conflicts: Vec::new(),
            },
        )));
        assert_eq!(draft.blocked(), None);
        let RefJob::Merge {
            request,
            source,
            branch,
        } = draft.job().unwrap()
        else {
            panic!("expected a merge job")
        };
        assert_eq!(source, "topic");
        assert_eq!(branch, "main");
        assert_eq!(request.source, "topic");
        assert_eq!(request.mode, MergeMode::MergeCommit);
        assert_eq!(request.message, None);
        assert!(!request.autostash && !request.allow_unrelated);

        // Typing another source makes the prediction stale again.
        draft.source.set_text("elsewhere");
        assert_eq!(draft.blocked(), Some(MergeBlock::Stale));
    }

    #[test]
    fn a_detached_head_and_an_empty_source_block_before_any_prediction() {
        let mut detached = MergeDraft::new(None, Some("topic".into()), 0);
        detached.preview = Some(Ok(preview("topic", Preview::UpToDate)));
        detached.previewed = Some("topic".into());
        assert_eq!(detached.blocked(), Some(MergeBlock::Detached));
        assert!(detached.job().unwrap_err().contains("detached"));
        assert_eq!(draft("").blocked(), Some(MergeBlock::NoSource));
    }

    #[test]
    fn the_prediction_reads_as_the_relation_then_the_outcome() {
        let mut draft = draft("topic");
        draft.previewed = Some("topic".into());
        draft.preview = Some(Ok(preview(
            "topic",
            Preview::FastForward {
                to: pitui_core::CommitHash("abcdef0123456789".to_string()),
            },
        )));
        assert_eq!(
            draft.preview_lines(),
            [
                "topic is 2 ahead of and 1 behind main.",
                "main can fast-forward to abcdef01."
            ]
        );
        draft.preview = Some(Ok(MergePreview {
            unknown: Some("one commit could not be read".to_string()),
            ..preview(
                "topic",
                Preview::Merge {
                    conflicts: vec![
                        pitui_core::GitPath::from("a.txt"),
                        pitui_core::GitPath::from("src/b.rs"),
                    ],
                },
            )
        }));
        assert_eq!(
            draft.preview_lines(),
            [
                "topic is 2 ahead of and 1 behind main.",
                "Conflicts predicted in 2 files: a.txt, src/b.rs.",
                "Git could not predict everything: one commit could not be read"
            ]
        );
        draft.preview = Some(Ok(preview("topic", Preview::Unrelated)));
        assert!(draft.preview_lines()[1].contains("Allow unrelated histories"));
        draft.preview = Some(Ok(preview("topic", Preview::UpToDate)));
        assert!(draft.preview_lines()[1].contains("nothing to merge"));
        draft.preview = Some(Err("fatal: bad revision".to_string()));
        assert!(draft.preview_lines().is_empty());
    }

    #[test]
    fn the_changes_sentence_names_the_autostash() {
        assert_eq!(
            draft("x").changes_text(),
            "The 2 local changes may be in the way; tick Autostash to stash them first."
        );
        let mut toggled = draft("x");
        toggled.autostash = true;
        assert_eq!(
            toggled.changes_text(),
            "The 2 local changes are stashed first and put back afterwards."
        );
        assert_eq!(
            MergeDraft::new(Some("main".into()), None, 1).changes_text(),
            "The 1 local change may be in the way; tick Autostash to stash them first."
        );
        assert_eq!(
            MergeDraft::new(Some("main".into()), None, 0).changes_text(),
            "No local changes to put away."
        );
    }

    #[test]
    fn the_rebase_waits_for_a_prediction_and_offers_its_commits() {
        let mut draft = RebaseDraft::new(Some("topic".into()), Some("main".into()), 0);
        assert_eq!(draft.title(), "Rebase topic onto main");
        assert_eq!(draft.blocked(), Some(MergeBlock::Stale));
        draft.previewed = Some("main".into());
        draft.preview = Some(Ok(RebasePreview {
            onto: "deadbeef".to_string(),
            onto_short: "deadbee".to_string(),
            branch: "topic".to_string(),
            up_to_date: false,
            commits: vec![
                pitui_git::desktop::merge_ops::Replay {
                    oid: pitui_core::CommitHash("1".repeat(40)),
                    short: "1111111".to_string(),
                    subject: "first".to_string(),
                    conflicts: Vec::new(),
                    unknown: None,
                },
                pitui_git::desktop::merge_ops::Replay {
                    oid: pitui_core::CommitHash("2".repeat(40)),
                    short: "2222222".to_string(),
                    subject: "second".to_string(),
                    conflicts: vec![pitui_core::GitPath::from("a.txt")],
                    unknown: Some("merge-tree failed".to_string()),
                },
            ],
        }));
        assert_eq!(draft.blocked(), None);
        assert_eq!(
            draft.preview_lines(),
            [
                "2 commits would be replayed onto deadbee.",
                "1111111 first applies cleanly.",
                "2222222 second would conflict in a.txt.",
                "Git could not predict everything: merge-tree failed"
            ]
        );
        let RefJob::Rebase {
            request,
            onto,
            branch,
        } = draft.job().unwrap()
        else {
            panic!("expected a rebase job")
        };
        assert_eq!(onto, "main");
        assert_eq!(branch, "topic");
        assert_eq!(request.branch.as_deref(), Some("topic"));
        assert!(!request.update_refs && !request.autostash);
        draft.update_refs = true;
        assert!(draft.request().update_refs);
        draft.onto.set_text("");
        assert_eq!(draft.blocked(), Some(MergeBlock::NoSource));
    }

    #[test]
    fn a_detached_rebase_targets_head_and_no_branch() {
        let mut draft = RebaseDraft::new(None, Some("main".into()), 0);
        draft.previewed = Some("main".into());
        draft.preview = Some(Ok(RebasePreview {
            onto: String::new(),
            onto_short: "deadbee".to_string(),
            branch: "HEAD".to_string(),
            up_to_date: true,
            commits: Vec::new(),
        }));
        assert_eq!(draft.title(), "Rebase HEAD onto main");
        assert_eq!(
            draft.preview_lines(),
            ["HEAD is already up to date with deadbee; nothing to rebase."]
        );
        let RefJob::Rebase { request, .. } = draft.job().unwrap() else {
            panic!("expected a rebase job")
        };
        assert_eq!(request.branch, None);
    }

    fn report(outcome: MergeOutcome, autostash: Autostash) -> MergeReport {
        MergeReport {
            outcome,
            autostash,
            said: Vec::new(),
        }
    }

    #[test]
    fn the_merge_report_reads_as_what_happened_and_what_became_of_the_stash() {
        let oid = pitui_core::CommitHash("abc".to_string());
        let outcome = merge_outcome(
            &report(
                MergeOutcome::Merged { oid: oid.clone() },
                Autostash::NotNeeded,
            ),
            "topic",
            "main",
        );
        assert_eq!(outcome.message, "Merged topic into main (abc).");
        assert!(outcome.warning.is_none());

        let outcome = merge_outcome(
            &report(MergeOutcome::Merged { oid }, Autostash::Applied),
            "topic",
            "main",
        );
        assert_eq!(
            outcome.message,
            "Merged topic into main (abc). The stashed changes are back in the working tree."
        );

        let conflicts = vec![pitui_core::GitPath::from("a.txt")];
        let outcome = merge_outcome(
            &report(
                MergeOutcome::Stopped {
                    conflicts: conflicts.clone(),
                },
                Autostash::Kept,
            ),
            "topic",
            "main",
        );
        assert_eq!(
            outcome.message,
            "The merge of topic into main stopped on 1 conflict. Git keeps the stashed changes until the operation is finished or aborted."
        );
        assert_eq!(
            outcome.warning.as_deref(),
            Some("Conflicts in 1 file: a.txt. The operation strip lists them.")
        );

        let outcome = merge_outcome(
            &report(MergeOutcome::Squashed { conflicts }, Autostash::NotNeeded),
            "topic",
            "main",
        );
        assert!(
            outcome
                .message
                .starts_with("Squashed topic into the index of main")
        );
        assert!(outcome.warning.unwrap().contains("a.txt"));
        let outcome = merge_outcome(
            &report(MergeOutcome::UpToDate, Autostash::NotNeeded),
            "topic",
            "main",
        );
        assert_eq!(outcome.message, "topic is already up to date with main.");
        let outcome = merge_outcome(
            &report(MergeOutcome::NotCommitted, Autostash::NotNeeded),
            "topic",
            "main",
        );
        assert!(outcome.message.contains("without committing"));
        let outcome = merge_outcome(
            &report(
                MergeOutcome::FastForwarded {
                    from: pitui_core::CommitHash("1".to_string()),
                    to: pitui_core::CommitHash("2".to_string()),
                },
                Autostash::Conflict,
            ),
            "topic",
            "main",
        );
        assert!(
            outcome
                .message
                .starts_with("Fast-forwarded main from 1 to 2.")
        );
        assert!(outcome.message.contains("could not be put back"));
    }

    #[test]
    fn the_rebase_report_reads_as_what_happened() {
        let finished = RebaseReport {
            outcome: RebaseOutcome::Finished {
                from: pitui_core::CommitHash("1".to_string()),
                to: pitui_core::CommitHash("2".to_string()),
                rebased: 3,
            },
            autostash: Autostash::Applied,
            said: Vec::new(),
        };
        assert_eq!(
            rebase_outcome(&finished, "topic", "main").message,
            "Rebased topic onto main: 3 commits, 1 \u{2192} 2. The stashed changes are back in the working tree."
        );
        let stopped = RebaseReport {
            outcome: RebaseOutcome::Stopped {
                conflicts: vec![
                    pitui_core::GitPath::from("a.txt"),
                    pitui_core::GitPath::from("b.txt"),
                ],
            },
            autostash: Autostash::NotNeeded,
            said: Vec::new(),
        };
        let outcome = rebase_outcome(&stopped, "topic", "main");
        assert_eq!(
            outcome.message,
            "The rebase of topic onto main stopped on 2 conflicts."
        );
        assert_eq!(
            outcome.warning.as_deref(),
            Some("Conflicts in 2 files: a.txt, b.txt. The operation strip lists them.")
        );
        let up_to_date = RebaseReport {
            outcome: RebaseOutcome::UpToDate,
            autostash: Autostash::NotNeeded,
            said: Vec::new(),
        };
        assert_eq!(
            rebase_outcome(&up_to_date, "topic", "main").message,
            "topic is already up to date with main."
        );
    }
}
