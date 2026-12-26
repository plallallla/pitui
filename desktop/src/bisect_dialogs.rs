//! Sentences for the bisect: what a mark achieved, what the strip says while
//! it runs, and where ending it returns to. The strip's buttons live in
//! `operation_bar.rs`; the marks themselves are `bisect_ops`'s.

use pitui_git::desktop::bisect_ops::{BisectCommit, BisectMark, BisectState};

use crate::ref_actions::RefOutcome;

/// The most suspects the ambiguity sentence lists.
const LISTED: usize = 5;

/// Where `git bisect reset` goes back to, as a sentence fragment: the branch
/// Git recorded, the commit while detached, or what Git wrote nothing about.
pub fn back_to(started_from: Option<&str>) -> String {
    match started_from {
        Some(from) if is_oid(from) => {
            format!("commit {}", from.chars().take(7).collect::<String>())
        }
        Some(from) => from.to_string(),
        None => "where it started".to_string(),
    }
}

fn is_oid(text: &str) -> bool {
    (7..=40).contains(&text.len()) && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// The first bad commit as the strip and the status bar name it.
pub fn first_bad_line(commit: &BisectCommit) -> String {
    format!(
        "{} {} is the first bad commit",
        commit.short, commit.subject
    )
}

/// The suspects a bisect could not choose between, as one sentence.
pub fn ambiguous_line(state: &BisectState) -> String {
    let listed: Vec<String> = state
        .candidates
        .iter()
        .take(LISTED)
        .map(|commit| format!("{} {}", commit.short, commit.subject))
        .collect();
    let more = state.candidates.len().saturating_sub(listed.len());
    format!(
        "Only skipped commits are left to test, so Git cannot name the first bad commit; it is \
         one of {}{}.",
        listed.join("; "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    )
}

/// What the job reports: the first bad commit when Git named it — or the
/// suspects when it could not — otherwise what Git said about how many
/// revisions and steps are left.
pub fn bisect_outcome(mark: &BisectMark) -> RefOutcome {
    let state = &mark.state;
    if mark.finished {
        let message = match &state.first_bad {
            Some(commit) => format!(
                "{}. End the bisect to return to {}.",
                first_bad_line(commit),
                back_to(state.started_from.as_deref())
            ),
            None => format!(
                "The bisect is over. End the bisect to return to {}.",
                back_to(state.started_from.as_deref())
            ),
        };
        return RefOutcome {
            message,
            warning: mark.ambiguous.then(|| ambiguous_line(state)),
            deleted: None,
        };
    }
    let message = if mark.said.trim().is_empty() {
        "Marked.".to_string()
    } else {
        mark.said.trim().to_string()
    };
    RefOutcome {
        message,
        warning: None,
        deleted: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pitui_core::CommitHash;

    fn commit(short: &str, subject: &str) -> BisectCommit {
        BisectCommit {
            oid: CommitHash("0".repeat(40)),
            short: short.to_string(),
            subject: subject.to_string(),
        }
    }

    fn state(candidates: Vec<BisectCommit>) -> BisectState {
        BisectState {
            running: true,
            started_from: Some("main".to_string()),
            good: vec![],
            bad: vec![],
            skipped: vec![],
            step: None,
            candidates,
            candidates_total: 0,
            candidates_known: false,
            first_bad: None,
            ambiguous: false,
        }
    }

    #[test]
    fn the_return_is_named_as_git_recorded_it() {
        assert_eq!(back_to(Some("main")), "main");
        assert_eq!(back_to(Some("abc1234")), "commit abc1234");
        assert_eq!(back_to(None), "where it started");
    }

    #[test]
    fn the_first_bad_commit_and_the_ambiguity_are_named() {
        assert_eq!(
            first_bad_line(&commit("d90e123", "Add parser")),
            "d90e123 Add parser is the first bad commit"
        );
        let mut ambiguous = state(vec![
            commit("d90e123", "Add parser"),
            commit("ab12c34", "Fix typo"),
        ]);
        ambiguous.ambiguous = true;
        assert_eq!(
            ambiguous_line(&ambiguous),
            "Only skipped commits are left to test, so Git cannot name the first bad commit; it \
             is one of d90e123 Add parser; ab12c34 Fix typo."
        );
        let many = state((0..7).map(|_| commit("0000000", "c")).collect());
        assert!(ambiguous_line(&many).ends_with(" and 2 more."));
    }

    #[test]
    fn the_outcome_names_the_first_bad_commit_or_what_git_said() {
        let mut finished = state(vec![]);
        finished.first_bad = Some(commit("d90e123", "Add parser"));
        let mark = BisectMark {
            said: String::new(),
            finished: true,
            ambiguous: false,
            state: finished,
        };
        assert_eq!(
            bisect_outcome(&mark).message,
            "d90e123 Add parser is the first bad commit. End the bisect to return to main."
        );
        assert!(bisect_outcome(&mark).warning.is_none());
        let mark = BisectMark {
            said: "Bisecting: 7 revisions left to test after this (roughly 3 steps)\n".to_string(),
            finished: false,
            ambiguous: false,
            state: state(vec![]),
        };
        let outcome = bisect_outcome(&mark);
        assert_eq!(
            outcome.message,
            "Bisecting: 7 revisions left to test after this (roughly 3 steps)"
        );
        assert!(outcome.warning.is_none());
    }
}
