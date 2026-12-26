//! Integration tests for the resets of the desktop client, all against
//! throwaway repositories on disk: what a reset would touch, counted; what each
//! mode did to `HEAD`, the index and the working tree — read from the
//! repository, never from an exit status — the backup branch created before
//! anything moves and the two ways it cannot be, what is refused before Git
//! runs, and the rule that a reset never runs over an operation Git has in
//! progress.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::CommitHash;
use pitui_git::desktop::reset_ops::{
    ResetError, ResetMode, ResetReport, backup_name, reset, reset_scope,
};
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
/// and no remote: resets never leave the repository. The Git of the fixture runs
/// with an empty configuration of its own; the boundary under test runs with
/// this process's, so the repository configures what a host could otherwise
/// decide — line endings, signing, identity.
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

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    /// The contents of the files named, to compare them in one go.
    fn files(&self, names: &[&str]) -> Vec<String> {
        names.iter().map(|name| self.read(name)).collect()
    }

    fn exists(&self, name: &str) -> bool {
        self.path.join(name).exists()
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

    /// The porcelain status with untracked files, leading spaces kept: they are
    /// the state.
    fn status(&self) -> String {
        self.git(&["status", "--porcelain", "--untracked-files=all"])
    }

    /// The two status letters of one path, leading spaces kept; empty when the
    /// path has no change to report.
    fn state_of(&self, name: &str) -> String {
        self.status()
            .lines()
            .find(|line| line.ends_with(&format!(" {name}")))
            .map_or_else(String::new, |line| {
                line.get(..2).unwrap_or_default().to_string()
            })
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

    /// A second commit on `main` adding `c.txt`, then three kinds of change on
    /// top: `a.txt` changed in the working tree only, `b.txt` changed and
    /// staged, and `u.txt` untracked. The commits, oldest first.
    fn dirty(&self) -> (CommitHash, CommitHash) {
        let initial = self.head();
        self.write("c.txt", "c\n");
        let second = self.commit("second", &["c.txt"]);
        self.write("a.txt", "unstaged\n");
        self.write("b.txt", "b changed\n");
        self.stage(&["b.txt"]);
        self.write("u.txt", "u\n");
        (initial, second)
    }

    /// `side` branches off `main` and adds one commit, so `main` can be reset
    /// to it; leaves `main` checked out. The commit `side` points at.
    fn ahead(&self) -> CommitHash {
        self.git(&["checkout", "--quiet", "-b", "side"]);
        self.write("c.txt", "c\n");
        let side = self.commit("side adds c", &["c.txt"]);
        self.checkout("main");
        side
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
}

#[test]
fn a_soft_reset_moves_head_and_leaves_the_index_and_the_working_tree_alone() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    let report = reset(&repo.path, &initial, ResetMode::Soft, None).unwrap();
    assert_eq!(
        report,
        ResetReport {
            from: Some(second.clone()),
            to: initial.clone(),
            mode: ResetMode::Soft,
            backup: None
        }
    );
    assert_eq!(repo.head(), initial);
    assert_eq!(repo.branch(), "main");
    // Nothing left the index or the working tree: `c.txt` is a staged addition
    // now, `b.txt` a staged change, `a.txt` an unstaged one.
    assert_eq!(repo.status(), " M a.txt\nM  b.txt\nA  c.txt\n?? u.txt");
    assert_eq!(
        repo.files(&["a.txt", "b.txt", "c.txt", "u.txt"]),
        ["unstaged\n", "b changed\n", "c\n", "u\n"]
    );
    // What the scope counts agrees with that.
    let scope = reset_scope(&repo.path).unwrap();
    assert_eq!(
        (
            scope.staged,
            scope.unstaged,
            scope.untracked,
            scope.conflicts
        ),
        (2, 1, 1, 0)
    );
    assert_eq!(scope.head, Some(initial.clone()));
    assert_eq!(scope.short, repo.short(&initial));
    assert_eq!(scope.subject, "initial");
}

#[test]
fn a_mixed_reset_resets_the_index_and_keeps_the_working_tree() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    let report = reset(&repo.path, &initial, ResetMode::Mixed, None).unwrap();
    assert_eq!(report.from, Some(second));
    assert_eq!(report.to, initial.clone());
    assert_eq!(report.mode, ResetMode::Mixed);
    assert_eq!(repo.head(), initial);
    // The index is the target's; every change is unstaged and `c.txt` untracked.
    assert_eq!(repo.status(), " M a.txt\n M b.txt\n?? c.txt\n?? u.txt");
    assert_eq!(
        repo.files(&["a.txt", "b.txt", "c.txt", "u.txt"]),
        ["unstaged\n", "b changed\n", "c\n", "u\n"]
    );
    let scope = reset_scope(&repo.path).unwrap();
    assert_eq!((scope.staged, scope.unstaged, scope.untracked), (0, 2, 2));
}

#[test]
fn a_hard_reset_matches_the_target_and_keeps_untracked_files() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    let report = reset(&repo.path, &initial, ResetMode::Hard, None).unwrap();
    assert_eq!(report.from, Some(second));
    assert_eq!(report.to, initial.clone());
    assert_eq!(report.mode, ResetMode::Hard);
    assert_eq!(repo.head(), initial);
    // Every file the index knew is the target's — `c.txt`, tracked before, is
    // gone — while a file no commit and no index ever held stays, untracked.
    assert_eq!(repo.files(&["a.txt", "b.txt"]), ["base\n", "b\n"]);
    assert!(!repo.exists("c.txt"));
    assert_eq!(repo.read("u.txt"), "u\n");
    assert_eq!(repo.status(), "?? u.txt");
}

#[test]
fn a_backup_branch_names_the_old_head_and_head_stays_where_it_was() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    let name = backup_name(Some("feature/x"), "20261226-120000");
    assert_eq!(name, "backup/feature-x-20261226-120000");
    let report = reset(&repo.path, &initial, ResetMode::Hard, Some(&name)).unwrap();
    assert_eq!(report.backup.as_deref(), Some(name.as_str()));
    // Created at the commit `HEAD` named before anything moved, and `HEAD`
    // stayed on the branch: the backup is a name, not a checkout.
    assert_eq!(repo.tip(&name), second);
    assert_eq!(repo.head(), initial);
    assert_eq!(repo.branch(), "main");
    // A plain branch: it tracks nothing.
    assert!(
        !repo
            .attempt(&["rev-parse", "--abbrev-ref", &format!("{name}@{{upstream}}")])
            .status
            .success()
    );
    // The name is built without a clock, and a detached `HEAD` backs up as HEAD.
    assert_eq!(
        backup_name(None, "20260101-000000"),
        "backup/HEAD-20260101-000000"
    );
    assert_eq!(backup_name(Some(""), "t"), "backup/HEAD-t");
    assert_eq!(
        backup_name(Some("release/1.2"), "t"),
        "backup/release-1.2-t"
    );
}

#[test]
fn an_existing_backup_name_is_refused_and_nothing_moves() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    let name = "backup/main-20261226-120000";
    repo.git(&["branch", name, &second.0]);
    let before = repo.status();
    match reset(&repo.path, &initial, ResetMode::Hard, Some(name)) {
        Err(ResetError::Options(reason)) => {
            assert!(reason.contains("exists already"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    // A name Git would not accept is refused the same way, before Git runs.
    match reset(&repo.path, &initial, ResetMode::Hard, Some("backup/..")) {
        Err(ResetError::Options(reason)) => {
            assert!(reason.contains("not a branch name"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    match reset(&repo.path, &initial, ResetMode::Hard, Some("   ")) {
        Err(ResetError::Options(reason)) => assert!(reason.contains("blank"), "{reason}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), second);
    assert_eq!(repo.tip(name), second);
    assert_eq!(repo.status(), before);
    // And the branch that exists is still the only one of that name.
    assert_eq!(repo.git(&["branch", "--list", name]), format!("  {name}"));
}

#[test]
fn a_backup_that_cannot_be_created_leaves_head_where_it_is() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    // A file where the `backup/` directory would be keeps Git from locking the
    // ref: the name is fine, nothing of that name exists, and Git cannot make it.
    fs::write(
        repo.path.join(".git/refs/heads/backup"),
        "not a directory\n",
    )
    .unwrap();
    let name = "backup/blocked-20261226-120000";
    match reset(&repo.path, &initial, ResetMode::Hard, Some(name)) {
        Err(ResetError::Backup {
            name: found,
            stderr,
        }) => {
            assert_eq!(found, name);
            assert!(stderr.contains("cannot lock ref"), "{stderr}");
        }
        other => panic!("expected the backup to fail, got {other:?}"),
    }
    // The sentence names the ref and what Git said, on one line.
    let error = ResetError::Backup {
        name: name.to_string(),
        stderr: "x".to_string(),
    };
    assert_eq!(
        error.to_string(),
        format!("The backup ref {name:?} could not be created, so nothing was reset: x")
    );
    // Nothing was reset — a hard one would have discarded the changes.
    assert_eq!(repo.head(), second);
    assert_eq!(repo.read("a.txt"), "unstaged\n");
    assert_eq!(repo.state_of("b.txt"), "M ");
    // An unborn branch has nothing committed to back up, backup or not.
    repo.git(&["checkout", "--quiet", "--orphan", "empty"]);
    let scope = reset_scope(&repo.path).unwrap();
    assert_eq!(scope.head, None);
    assert_eq!((scope.short.as_str(), scope.subject.as_str()), ("", ""));
    match reset(&repo.path, &second, ResetMode::Mixed, Some("backup/empty")) {
        Err(ResetError::Options(reason)) => {
            assert!(reason.contains("no commit yet"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    // Without a backup it is a reset like any other, and the branch is born.
    let report = reset(&repo.path, &second, ResetMode::Mixed, None).unwrap();
    assert_eq!(report.from, None);
    assert_eq!(report.to, second.clone());
    assert_eq!(repo.branch(), "empty");
    assert_eq!(repo.head(), second);
}

#[test]
fn a_reset_during_a_stopped_merge_is_refused() {
    let repo = Repo::new();
    repo.write("c.txt", "c\n");
    let target = repo.commit("second", &["c.txt"]);
    repo.write("d.txt", "d\n");
    repo.commit("third", &["d.txt"]);
    let side = repo.stop_on_conflict();
    // `main` moved by its own commit while `side` was made.
    let tip = repo.head();
    match reset(&repo.path, &target, ResetMode::Hard, None) {
        Err(ResetError::Busy(reason)) => {
            assert!(reason.contains("merge in progress"), "{reason}")
        }
        other => panic!("expected a busy refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), tip);
    assert!(repo.exists(".git/MERGE_HEAD"));
    assert_eq!(repo.unmerged(), ["a.txt"]);
    // A stopped cherry-pick is refused the same way.
    repo.git(&["merge", "--abort"]);
    repo.attempt(&["cherry-pick", "--", &side.0]);
    assert_eq!(repo.unmerged(), ["a.txt"]);
    match reset(&repo.path, &tip, ResetMode::Soft, None) {
        Err(ResetError::Busy(reason)) => {
            assert!(reason.contains("cherry-pick in progress"), "{reason}")
        }
        other => panic!("expected a busy refusal, got {other:?}"),
    }
    repo.git(&["cherry-pick", "--abort"]);
    // Unmerged paths with no operation at all — what `merge --quit` leaves — are
    // refused too: a hard reset would throw them away without a word.
    repo.attempt(&["merge", "--no-edit", "--no-autostash", "--", &side.0]);
    repo.git(&["merge", "--quit"]);
    assert!(!repo.exists(".git/MERGE_HEAD"));
    assert_eq!(repo.unmerged(), ["a.txt"]);
    let scope = reset_scope(&repo.path).unwrap();
    assert_eq!(scope.conflicts, 1);
    match reset(&repo.path, &tip, ResetMode::Mixed, None) {
        Err(ResetError::Busy(reason)) => {
            assert!(reason.contains("1 path is still unmerged"), "{reason}")
        }
        other => panic!("expected a busy refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), tip);
    assert_eq!(repo.unmerged(), ["a.txt"]);
}

#[test]
fn a_target_that_is_no_commit_is_refused_before_git_runs() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    match reset(
        &repo.path,
        &CommitHash("abc123".into()),
        ResetMode::Hard,
        None,
    ) {
        Err(ResetError::Options(reason)) => {
            assert!(reason.contains("not a full commit id"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    let nowhere = CommitHash("ab".repeat(20));
    match reset(&repo.path, &nowhere, ResetMode::Hard, None) {
        Err(ResetError::Unknown(reason)) => {
            assert!(reason.contains(&nowhere.0), "{reason}")
        }
        other => panic!("expected Git's words, got {other:?}"),
    }
    let tree = CommitHash(repo.git(&["rev-parse", &format!("{}^{{tree}}", initial.0)]));
    match reset(&repo.path, &tree, ResetMode::Hard, None) {
        Err(ResetError::Unknown(reason)) => assert!(reason.contains(&tree.0), "{reason}"),
        other => panic!("expected Git's words, got {other:?}"),
    }
    // Nothing moved, and the changes are all still there.
    assert_eq!(repo.head(), second);
    assert_eq!(repo.read("a.txt"), "unstaged\n");
    assert_eq!(repo.state_of("b.txt"), "M ");
}

#[test]
fn head_names_the_target_afterwards_wherever_it_came_from() {
    let repo = Repo::new();
    let initial = repo.head();
    // A commit on another branch: `HEAD` and `main` move to it, and a soft
    // reset leaves the index where it was, so `c.txt` — in the target, not in
    // the index — is a staged deletion afterwards.
    let side = repo.ahead();
    let report = reset(&repo.path, &side, ResetMode::Soft, None).unwrap();
    assert_eq!(report.from, Some(initial.clone()));
    assert_eq!(report.to, side.clone());
    assert_eq!(repo.head(), side);
    assert_eq!(repo.branch(), "main");
    assert_eq!(repo.tip("main"), side);
    assert_eq!(repo.state_of("c.txt"), "D ");
    // A mixed reset puts the index on the target: the file is in the index and
    // not in the working tree.
    let report = reset(&repo.path, &side, ResetMode::Mixed, None).unwrap();
    assert_eq!(report.from, Some(side.clone()));
    assert_eq!(report.to, side);
    assert_eq!(repo.state_of("c.txt"), " D");
    assert!(!repo.exists("c.txt"));
    // The target being `HEAD` is a reset that moves nothing, not a refusal.
    let report = reset(&repo.path, &side, ResetMode::Hard, None).unwrap();
    assert_eq!(report.from, Some(side.clone()));
    assert_eq!(report.to, side);
    assert_eq!(repo.status(), "");
    assert_eq!(repo.read("c.txt"), "c\n");
    // And a reset to the first commit is the same again.
    let report = reset(&repo.path, &initial, ResetMode::Hard, None).unwrap();
    assert_eq!(report.to, initial.clone());
    assert_eq!(repo.head(), initial);
    assert!(!repo.exists("c.txt"));
}

#[test]
fn every_mode_names_its_flag_and_the_scope_counts_each_change_once() {
    let repo = Repo::new();
    let (initial, second) = repo.dirty();
    assert_eq!(ResetMode::Soft.flag(), "--soft");
    assert_eq!(ResetMode::Mixed.flag(), "--mixed");
    assert_eq!(ResetMode::Hard.flag(), "--hard");
    assert_eq!(ResetMode::default(), ResetMode::Mixed);
    // A path both staged and unstaged counts once in each: `b.txt` is both.
    repo.write("b.txt", "b changed again\n");
    let scope = reset_scope(&repo.path).unwrap();
    assert_eq!((scope.staged, scope.unstaged, scope.untracked), (1, 2, 1));
    // Resetting does not change what the mode says it does.
    let report = reset(&repo.path, &initial, ResetMode::Soft, None).unwrap();
    assert_eq!(report.mode.name(), "soft");
    assert_eq!(report.from, Some(second));
}
