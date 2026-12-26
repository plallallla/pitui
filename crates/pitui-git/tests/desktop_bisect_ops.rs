//! Integration tests for the bisect of the desktop client, all against
//! throwaway repositories on disk: a bisect started by this client from a bad
//! tip and good ancestors, its state read back from Git's refs and region —
//! the suspects, the step, the decision — the marks that finish it or leave it
//! ambiguous, and the way back; all read from the repository, never from an
//! exit status. What is refused before Git runs leaves no bisect behind.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::CommitHash;
use pitui_git::desktop::bisect_ops::{
    BisectCommit, BisectError, BisectStart, Mark, mark, regions, reset, start, state,
};
use pitui_git::desktop::{Operation, Progress, probe};
use tempfile::TempDir;

const AUTHOR: &str = "Pitui Test";
const EMAIL: &str = "pitui@example.invalid";

/// Variables that would point the throwaway repository at the caller's, for
/// example when the tests run from inside a Git hook.
const INHERITED_REPO_ENV: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Identity the caller's environment may already carry; the throwaway
/// repositories name their own.
const INHERITED_IDENTITY_ENV: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// A throwaway repository in `<temp>/repo` with two files committed on `main`
/// and no remote: a bisect never leaves the repository. The Git of the fixture
/// runs with an empty configuration of its own; the boundary under test runs
/// with this process's, so the repository configures what a host could
/// otherwise decide — line endings, signing, identity.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let path = temp.path().join("repo");
        fs::create_dir_all(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            path,
        };
        repository.git(&["init", "--quiet", "-b", "main"]);
        // The files a test writes are the same bytes everywhere, so a fixture
        // reads back identically on macOS and on Windows.
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", AUTHOR]);
        repository.git(&["config", "user.email", EMAIL]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository.write("a.txt", "base\n");
        repository.write("b.txt", "b\n");
        repository.commit("initial", &["a.txt", "b.txt"]);
        repository
    }

    /// The Git process of the fixture: an empty configuration of its own, and
    /// neither a repository nor an identity of the caller's environment.
    fn command(&self, directory: &Path) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", ":");
        for name in INHERITED_REPO_ENV {
            command.env_remove(name);
        }
        for name in INHERITED_IDENTITY_ENV {
            command.env_remove(name);
        }
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self
            .command(&self.path)
            .args(args)
            .output()
            .expect("git executable to run");
        assert!(
            output.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }

    /// Runs Git where a failure is part of the fixture, for example a merge that
    /// is meant to stop on a conflict.
    fn attempt(&self, args: &[&str]) -> Output {
        self.command(&self.path).args(args).output().unwrap()
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn exists(&self, name: &str) -> bool {
        self.path.join(name).exists()
    }

    /// Whether Git has a bisect in progress, by its own state file.
    fn bisecting(&self) -> bool {
        self.exists(".git/BISECT_LOG")
    }

    fn stage(&self, paths: &[&str]) {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        self.git(&add);
    }

    /// A fixture commit of the files named, with the identity of the
    /// repository; the new `HEAD`.
    fn commit(&self, message: &str, paths: &[&str]) -> CommitHash {
        self.stage(paths);
        self.git(&["commit", "--quiet", "-m", message]);
        self.head()
    }

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    /// The commit a branch points at.
    fn tip(&self, branch: &str) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "--verify", &format!("refs/heads/{branch}")]))
    }

    fn branch(&self) -> String {
        self.git(&["branch", "--show-current"])
    }

    fn checkout(&self, branch: &str) {
        self.git(&["checkout", "--quiet", branch]);
    }

    /// The subject of a commit.
    fn subject(&self, oid: &CommitHash) -> String {
        self.git(&["log", "-1", "--format=%s", &oid.0])
    }

    /// The unmerged paths of the index, as Git lists them.
    fn unmerged(&self) -> Vec<String> {
        self.git(&["diff", "--name-only", "--diff-filter=U"])
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    }

    /// Abbreviated the way Git abbreviates `oid` in this repository.
    fn short(&self, oid: &CommitHash) -> String {
        self.git(&["rev-parse", "--short", &oid.0])
    }

    /// One commit on `main` per subject, each adding a file named after it.
    /// The commits, oldest first.
    fn series(&self, subjects: &[&str]) -> Vec<CommitHash> {
        subjects
            .iter()
            .map(|subject| {
                self.write(&format!("{subject}.txt"), &format!("{subject}\n"));
                self.commit(subject, &[&format!("{subject}.txt")])
            })
            .collect()
    }

    /// `side` and `main` each add a commit off the same base and disagree on
    /// `a.txt`, so merging `side` into `main` stops on a conflict; leaves `main`
    /// checked out. The commit `side` points at.
    fn diverge(&self) -> CommitHash {
        self.git(&["checkout", "--quiet", "-b", "side"]);
        self.write("a.txt", "theirs\n");
        self.write("d.txt", "d\n");
        let side = self.commit("side rewrites a", &["a.txt", "d.txt"]);
        self.checkout("main");
        self.write("a.txt", "ours\n");
        self.write("e.txt", "e\n");
        self.commit("main rewrites a", &["a.txt", "e.txt"]);
        side
    }

    /// Stops a merge of `side` into `main` on the conflict of `a.txt`, as the
    /// client finds it. The commit `side` points at.
    fn stop_on_conflict(&self) -> CommitHash {
        let side = self.diverge();
        self.attempt(&["merge", "--no-edit", "--no-autostash", "--", &side.0]);
        assert_eq!(self.unmerged(), ["a.txt"]);
        side
    }

    /// The bisect region as Git lists it: the ancestors of the bad commit that
    /// no good commit reaches, newest first in topological order.
    fn suspects(&self) -> Vec<String> {
        self.git(&[
            "rev-list",
            "--topo-order",
            "refs/bisect/bad",
            "--not",
            "--glob=refs/bisect/good-*",
        ])
        .lines()
        .map(str::to_string)
        .collect()
    }
}

/// The ids of the commits listed, in order.
fn oids(commits: &[BisectCommit]) -> Vec<CommitHash> {
    commits.iter().map(|commit| commit.oid.clone()).collect()
}

/// What Git said with the quotes Git 2.56 puts around the terms dropped
/// ("waiting for 'bad' commit"); older Git says the same without them.
fn unquoted(said: &str) -> String {
    said.replace("'bad'", "bad").replace("'good'", "good")
}

/// A repository with ten commits on `main` after the initial one, and a bisect
/// started from its tip as bad and `c1` as good: nine suspects.
fn started() -> (Repo, Vec<CommitHash>) {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8", "c9", "c10"]);
    let report = start(
        &repo.path,
        &BisectStart {
            bad: Some(commits[9].clone()),
            good: vec![commits[0].clone()],
        },
    )
    .unwrap();
    assert!(report.state.running);
    (repo, commits)
}

#[test]
fn without_a_bisect_the_state_is_idle_and_the_regions_are_empty() {
    let repo = Repo::new();
    repo.series(&["c1", "c2"]);
    let state = state(&repo.path).unwrap();
    assert!(!state.running);
    assert!(state.started_from.is_none());
    assert!(state.good.is_empty() && state.bad.is_empty() && state.skipped.is_empty());
    assert!(state.step.is_none());
    assert!(state.candidates.is_empty());
    assert_eq!(state.candidates_total, 0);
    assert!(!state.candidates_known);
    assert!(state.first_bad.is_none());
    assert!(!state.ambiguous);
    let regions = regions(&repo.path).unwrap();
    assert!(regions.suspects.is_empty());
    assert!(regions.from_bad.is_empty() && regions.from_good.is_empty());
    assert!(!regions.truncated);
    assert!(!repo.bisecting());
}

#[test]
fn a_bisect_starts_from_a_bad_tip_and_a_good_ancestor_and_steps_into_the_region() {
    let (repo, commits) = started();
    let state = state(&repo.path).unwrap();
    assert!(state.running);
    assert_eq!(state.started_from.as_deref(), Some("main"));
    assert_eq!(oids(&state.good), [commits[0].clone()]);
    assert_eq!(state.good[0].subject, "c1");
    assert_eq!(state.good[0].short, repo.short(&commits[0]));
    assert_eq!(oids(&state.bad), [commits[9].clone()]);
    assert_eq!(state.bad[0].subject, "c10");
    assert!(state.skipped.is_empty());
    // Eight suspects between the good commit and the bad one, and Git stepped
    // onto one of them.
    let step = state.step.as_ref().expect("a step");
    assert!(repo.suspects().contains(&step.oid.0));
    assert_eq!(repo.head(), step.oid);
    assert_eq!(step.subject, repo.subject(&step.oid));
    assert_eq!(step.short, repo.short(&step.oid));
    assert_eq!(state.candidates_total, 8);
    assert_eq!(state.candidates.len(), 8);
    assert!(state.candidates_known);
    assert!(
        state
            .candidates
            .iter()
            .all(|commit| repo.suspects().contains(&commit.oid.0))
    );
    assert!(state.first_bad.is_none());
    assert!(!state.ambiguous);
    // Git left the branch to stand on the step.
    assert_eq!(repo.branch(), "");
    assert_eq!(repo.tip("main"), commits[9]);
    assert!(repo.bisecting());
    // The in-progress view of the client knows it as a bisect.
    assert!(matches!(
        probe(&repo.path).unwrap(),
        Progress::Running(ref ongoing) if matches!(ongoing.operation, Operation::Bisect { .. })
    ));
}

#[test]
fn a_mark_that_leaves_the_bad_commit_alone_names_the_first_bad_commit() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let initial = CommitHash(repo.git(&["rev-parse", "HEAD~2"]));
    let report = start(
        &repo.path,
        &BisectStart {
            bad: Some(commits[1].clone()),
            good: vec![initial.clone()],
        },
    )
    .unwrap();
    assert!(!report.finished);
    assert_eq!(
        oids(&report.state.step.iter().cloned().collect::<Vec<_>>()),
        [commits[0].clone()]
    );
    assert_eq!(report.state.candidates_total, 1);
    assert!(report.said.contains("Bisecting:"), "{}", report.said);
    // The one suspect is bad: the bisect is done, and Git's dump is left out.
    let report = mark(&repo.path, Mark::Bad, &[]).unwrap();
    assert!(report.finished);
    assert!(!report.ambiguous);
    assert_eq!(
        report
            .state
            .first_bad
            .as_ref()
            .map(|commit| commit.oid.clone()),
        Some(commits[0].clone())
    );
    assert_eq!(
        report
            .state
            .first_bad
            .as_ref()
            .map(|commit| commit.subject.clone()),
        Some("c1".to_string())
    );
    assert!(
        unquoted(&report.said).contains("is the first bad commit"),
        "{}",
        report.said
    );
    assert!(!report.said.contains("diff --git"), "{}", report.said);
    assert!(report.state.step.is_none());
    assert!(report.state.candidates.is_empty());
    assert_eq!(report.state.candidates_total, 0);
    assert_eq!(report.state.skipped, Vec::<BisectCommit>::new());
    let state = state(&repo.path).unwrap();
    assert!(state.running);
    assert_eq!(oids(&state.good), [initial]);
    assert_eq!(oids(&state.bad), [commits[0].clone()]);
    assert_eq!(repo.head(), commits[0]);
}

#[test]
fn a_reset_returns_to_the_branch_the_bisect_started_from() {
    let (repo, commits) = started();
    let from = repo.head();
    let report = reset(&repo.path).unwrap();
    assert_eq!(report.from, Some(from));
    assert_eq!(report.to, Some(commits[9].clone()));
    assert!(report.back);
    assert_eq!(report.branch.as_deref(), Some("main"));
    assert!(
        report.said.contains("Switched to branch 'main'"),
        "{}",
        report.said
    );
    assert_eq!(repo.branch(), "main");
    assert_eq!(repo.head(), commits[9]);
    assert!(!repo.bisecting());
    let state = state(&repo.path).unwrap();
    assert!(!state.running);
    assert!(state.started_from.is_none());
    assert!(regions(&repo.path).unwrap().suspects.is_empty());
    // Once back, there is nothing to reset.
    assert_eq!(reset(&repo.path).unwrap_err(), BisectError::NotRunning);
}

#[test]
fn skipping_the_only_candidate_leaves_the_bisect_ambiguous() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let initial = CommitHash(repo.git(&["rev-parse", "HEAD~2"]));
    start(
        &repo.path,
        &BisectStart {
            bad: Some(commits[1].clone()),
            good: vec![initial],
        },
    )
    .unwrap();
    let report = mark(&repo.path, Mark::Skip, &[]).unwrap();
    assert!(report.ambiguous);
    assert!(!report.finished);
    assert!(report.said.contains("could be any of"), "{}", report.said);
    assert!(report.state.step.is_none());
    assert!(report.state.first_bad.is_none());
    assert_eq!(oids(&report.state.skipped), [commits[0].clone()]);
    // The skipped commit is still a suspect: it may be the first bad one.
    assert_eq!(oids(&report.state.candidates), [commits[0].clone()]);
    assert_eq!(report.state.candidates_total, 1);
    assert_eq!(
        repo.suspects(),
        [commits[1].0.as_str(), commits[0].0.as_str()]
            .map(String::from)
            .to_vec()
    );
    let state = state(&repo.path).unwrap();
    assert!(state.ambiguous);
    assert_eq!(repo.head(), commits[0]);
    // Git's own way out of it.
    let report = reset(&repo.path).unwrap();
    assert!(report.back);
    assert_eq!(report.branch.as_deref(), Some("main"));
}

#[test]
fn marking_and_resetting_without_a_bisect_are_refused_before_git_runs() {
    let repo = Repo::new();
    repo.series(&["c1", "c2"]);
    assert_eq!(
        mark(&repo.path, Mark::Good, &[]).unwrap_err(),
        BisectError::NotRunning
    );
    assert_eq!(
        mark(&repo.path, Mark::Bad, &[]).unwrap_err(),
        BisectError::NotRunning
    );
    assert_eq!(
        mark(&repo.path, Mark::Skip, &[]).unwrap_err(),
        BisectError::NotRunning
    );
    assert_eq!(reset(&repo.path).unwrap_err(), BisectError::NotRunning);
    assert!(!repo.bisecting());
    // Ids this client never hands to Git, and a full one of no commit.
    assert!(matches!(
        start(
            &repo.path,
            &BisectStart {
                bad: Some(CommitHash("abc".to_string())),
                good: vec![],
            }
        )
        .unwrap_err(),
        BisectError::Options(_)
    ));
    let missing = "0123456789abcdef0123456789abcdef01234567";
    assert!(matches!(
        start(
            &repo.path,
            &BisectStart {
                bad: None,
                good: vec![CommitHash(missing.to_string())],
            }
        )
        .unwrap_err(),
        BisectError::Unknown(_)
    ));
    assert!(!repo.bisecting());
}

#[test]
fn a_bisect_cannot_start_over_an_operation_git_has_in_progress() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    repo.stop_on_conflict();
    let before = repo.head();
    let error = start(
        &repo.path,
        &BisectStart {
            bad: Some(commits[1].clone()),
            good: vec![],
        },
    )
    .unwrap_err();
    match error {
        BisectError::Busy(reason) => assert!(reason.contains("merge in progress"), "{reason}"),
        other => panic!("expected a busy repository, got {other:?}"),
    }
    assert!(!repo.bisecting());
    assert_eq!(repo.unmerged(), ["a.txt"]);
    assert_eq!(repo.head(), before);
}

#[test]
fn a_bisect_cannot_start_twice() {
    let (repo, _commits) = started();
    let before = state(&repo.path).unwrap();
    let error = start(
        &repo.path,
        &BisectStart {
            bad: Some(repo.head()),
            good: vec![],
        },
    )
    .unwrap_err();
    assert_eq!(error, BisectError::AlreadyRunning);
    // The first bisect stands as it was.
    let after = state(&repo.path).unwrap();
    assert_eq!(after, before);
    assert_eq!(repo.suspects().len(), 9);
}

#[test]
fn the_regions_agree_with_what_rev_list_says() {
    let (repo, commits) = started();
    let regions = regions(&repo.path).unwrap();
    let suspects = repo.suspects();
    assert_eq!(suspects.len(), 9);
    assert_eq!(regions.suspects, suspects);
    assert!(!regions.truncated);
    // Split at the step: what a bad step would make bad, and what a good step
    // would make good, together the whole region.
    let head = repo.head().0;
    let split = suspects
        .iter()
        .position(|suspect| *suspect == head)
        .expect("the step is in the region");
    assert_eq!(regions.from_bad, suspects[..split].to_vec());
    assert_eq!(regions.from_good, suspects[split..].to_vec());
    assert!(!regions.from_bad.is_empty());
    assert_eq!(regions.from_good[0], head);
    assert_eq!(
        regions.from_bad.len() + regions.from_good.len(),
        suspects.len()
    );
    assert_eq!(suspects[0], commits[9].0);
    // The state's candidates are the region without the bad commit.
    let state = state(&repo.path).unwrap();
    assert_eq!(
        oids(&state.candidates)
            .iter()
            .map(|oid| oid.0.clone())
            .collect::<Vec<_>>(),
        suspects[1..].to_vec()
    );
}

#[test]
fn a_detached_bisect_returns_to_the_commit() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let initial = CommitHash(repo.git(&["rev-parse", "HEAD~2"]));
    repo.git(&["checkout", "--quiet", "--detach", &commits[1].0]);
    start(
        &repo.path,
        &BisectStart {
            bad: Some(commits[1].clone()),
            good: vec![initial],
        },
    )
    .unwrap();
    let state = state(&repo.path).unwrap();
    assert_eq!(state.started_from.as_deref(), Some(commits[1].0.as_str()));
    let report = reset(&repo.path).unwrap();
    assert_eq!(report.to, Some(commits[1].clone()));
    assert!(report.back);
    assert_eq!(report.branch, None);
    assert!(report.said.contains("HEAD is now at"), "{}", report.said);
    assert_eq!(repo.branch(), "");
    assert!(!repo.bisecting());
}

#[test]
fn a_start_with_good_commits_alone_waits_for_the_bad_one() {
    let repo = Repo::new();
    let commits = repo.series(&["c1", "c2"]);
    let initial = CommitHash(repo.git(&["rev-parse", "HEAD~2"]));
    let report = start(
        &repo.path,
        &BisectStart {
            bad: None,
            good: vec![initial.clone(), commits[0].clone()],
        },
    )
    .unwrap();
    assert!(report.state.running);
    assert!(
        unquoted(&report.said).contains("waiting for bad commit"),
        "{}",
        report.said
    );
    assert!(report.state.bad.is_empty());
    assert_eq!(oids(&report.state.good).len(), 2);
    assert!(report.state.good.iter().any(|commit| commit.oid == initial));
    assert!(
        report
            .state
            .good
            .iter()
            .any(|commit| commit.oid == commits[0])
    );
    assert!(!report.state.candidates_known);
    assert!(report.state.step.is_none());
    assert!(report.state.candidates.is_empty());
    assert_eq!(report.state.candidates_total, 0);
    assert!(!report.state.ambiguous);
    // Nothing to step onto yet: `HEAD` stayed on the branch.
    assert_eq!(repo.head(), commits[1]);
    assert_eq!(repo.branch(), "main");
    let report = reset(&repo.path).unwrap();
    assert!(report.back);
    assert_eq!(report.branch.as_deref(), Some("main"));
}

#[test]
fn a_mark_by_id_judges_that_commit_wherever_head_is() {
    let (repo, commits) = started();
    let report = mark(&repo.path, Mark::Good, &[commits[4].clone()]).unwrap();
    assert!(!report.finished);
    assert!(!report.ambiguous);
    assert_eq!(report.state.good.len(), 2);
    assert!(
        report
            .state
            .good
            .iter()
            .any(|commit| commit.oid == commits[0])
    );
    assert!(
        report
            .state
            .good
            .iter()
            .any(|commit| commit.oid == commits[4])
    );
    // Four suspects between `c5` and the bad tip, and Git stepped onto one.
    assert_eq!(report.state.candidates_total, 4);
    let step = report.state.step.as_ref().expect("a step");
    assert!(commits[5..9].contains(&step.oid), "{step:?}");
    assert_eq!(repo.head(), step.oid);
    assert_eq!(report.state.candidates.len(), 4);
    assert!(
        report
            .state
            .candidates
            .iter()
            .all(|commit| commits[5..9].contains(&commit.oid))
    );
}
