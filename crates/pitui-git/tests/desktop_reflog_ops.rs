//! Integration tests for the reflog of `HEAD` in the desktop client, all
//! against throwaway repositories on disk: the list newest first with its
//! selectors, descriptions and times; which commits no ref reaches any more
//! after a reset and which a tag keeps; a branch made from a lost commit without
//! moving `HEAD`; a commit that is not in the repository, which is never
//! offered as present; an empty log; and the refusals before Git runs.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use pitui_core::CommitHash;
use pitui_git::desktop::{
    ongoing::{self, Progress},
    reflog_ops::{MAX_REFLOG, ReflogEntry, ReflogError, branch_from, reflog},
    reset_ops::{ResetMode, reset},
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
/// and no remote: nothing here leaves the repository. The Git of the fixture
/// runs with an empty configuration of its own; the boundary under test runs
/// with this process's, so the repository configures what a host could otherwise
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

    /// Runs Git where a failure is part of the fixture.
    fn attempt(&self, args: &[&str]) -> bool {
        self.command(&self.path)
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap()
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

    /// The porcelain status without untracked files, leading spaces kept: they
    /// are the state.
    fn status(&self) -> String {
        self.git(&["status", "--porcelain", "--untracked-files=no"])
    }

    /// Abbreviated the way Git abbreviates `oid` in this repository.
    fn short(&self, oid: &CommitHash) -> String {
        self.git(&["rev-parse", "--short", &oid.0])
    }

    /// Appends a line to the reflog of `HEAD` by hand, as a Git of another
    /// version or a person with an editor might have: the `oid` it names need
    /// not be in the repository at all.
    fn forge(&self, oid: &CommitHash, description: &str) {
        let old = self.head().0;
        let line = format!(
            "{old} {} {AUTHOR} <{EMAIL}> 1798200000 +0800\t{description}\n",
            oid.0
        );
        let mut log = OpenOptions::new()
            .append(true)
            .open(self.path.join(".git/logs/HEAD"))
            .unwrap();
        log.write_all(line.as_bytes()).unwrap();
    }
}

/// The reflog of `repo`, read through the client.
fn entries(repo: &Repo) -> Vec<ReflogEntry> {
    reflog(&repo.path, 100).unwrap()
}

/// The entry for `oid`, newest first.
fn entry<'a>(entries: &'a [ReflogEntry], oid: &CommitHash) -> Option<&'a ReflogEntry> {
    entries.iter().find(|entry| entry.oid == *oid)
}

/// Whether `time` is shaped like Git's `%ci`: `2026-12-26 15:49:28 +0800`.
fn looks_like_a_time(time: &str) -> bool {
    let bytes = time.as_bytes();
    bytes.len() == 25
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b' '
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b' '
        && (bytes[20] == b'+' || bytes[20] == b'-')
}

#[test]
fn the_reflog_is_newest_first_with_a_selector_a_description_and_a_time() {
    let repo = Repo::new();
    let initial = repo.head();
    repo.write("c.txt", "c\n");
    let second = repo.commit("second", &["c.txt"]);
    repo.git(&["checkout", "--quiet", "-b", "side"]);
    let list = entries(&repo);
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].oid, second);
    assert_eq!(list[0].selector, "HEAD@{0}");
    assert_eq!(list[0].description, "checkout: moving from main to side");
    assert_eq!(list[1].oid, second.clone());
    assert_eq!(list[1].selector, "HEAD@{1}");
    assert_eq!(list[1].short, repo.short(&second));
    assert_eq!(list[1].description, "commit: second");
    assert_eq!(list[2].oid, initial.clone());
    assert_eq!(list[2].selector, "HEAD@{2}");
    assert_eq!(list[2].description, "commit (initial): initial");
    for entry in &list {
        assert!(looks_like_a_time(&entry.time), "{:?}", entry.time);
        assert!(entry.present);
        assert!(!entry.lost, "every commit is on a branch");
    }
    // The limit counts from the newest, and is never below one.
    let two = reflog(&repo.path, 2).unwrap();
    assert_eq!(two.len(), 2);
    assert_eq!(two[1].selector, "HEAD@{1}");
    let one = reflog(&repo.path, 0).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].selector, "HEAD@{0}");
    assert_eq!(reflog(&repo.path, MAX_REFLOG).unwrap().len(), 3);
    assert_eq!(reflog(&repo.path, usize::MAX).unwrap().len(), 3);
    // Reading changes nothing.
    assert_eq!(repo.head(), second);
    assert_eq!(repo.branch(), "side");
    assert_eq!(repo.status(), "");
}

#[test]
fn a_commit_is_lost_once_no_ref_reaches_it_and_a_branch_brings_it_back() {
    let repo = Repo::new();
    let initial = repo.head();
    repo.write("c.txt", "c\n");
    let second = repo.commit("second", &["c.txt"]);
    repo.write("d.txt", "d\n");
    let third = repo.commit("third", &["d.txt"]);
    // A tag reaches the middle one whatever happens to the branch.
    repo.git(&["tag", "keep", &second.0]);
    assert!(entries(&repo).iter().all(|entry| !entry.lost));
    let report = reset(&repo.path, &initial, ResetMode::Hard, None).unwrap();
    assert_eq!(report.from, Some(third.clone()));
    let list = entries(&repo);
    // The newest entry is the reset itself, on a commit the branch names; the
    // client hands Git the full id, so that is what Git wrote down.
    assert_eq!(list[0].oid, initial.clone());
    assert_eq!(
        list[0].description,
        format!("reset: moving to {}", initial.0)
    );
    assert!(!list[0].lost);
    // The tip the branch left is lost: present, and reached by no ref.
    let lost = entry(&list, &third).expect("the old tip is in the reflog");
    assert!(lost.present);
    assert!(lost.lost);
    // The tagged one is not.
    let kept = entry(&list, &second).expect("the tagged commit is in the reflog");
    assert!(kept.present);
    assert!(!kept.lost);
    // A branch at the lost commit, without moving `HEAD` or touching a file.
    branch_from(&repo.path, "recovered", &third).unwrap();
    assert_eq!(repo.head(), initial);
    assert_eq!(repo.branch(), "main");
    assert_eq!(repo.tip("recovered"), third);
    assert_eq!(repo.status(), "");
    assert!(!repo.exists("d.txt"));
    assert!(entries(&repo).iter().all(|entry| !entry.lost));
    // A plain branch: it tracks nothing, and the client's own probe sees no
    // operation in progress.
    assert!(!repo.attempt(&["rev-parse", "--abbrev-ref", "recovered@{upstream}"]));
    assert_eq!(ongoing::probe(&repo.path).unwrap(), Progress::None);
}

#[test]
fn a_commit_that_is_not_there_is_neither_listed_as_present_nor_recoverable() {
    let repo = Repo::new();
    let initial = repo.head();
    // Two lines Git did not write: one naming an object that was never in the
    // repository, one naming a blob.
    let nowhere = CommitHash("ab".repeat(20));
    let blob = CommitHash(repo.git(&["hash-object", "-w", "a.txt"]));
    repo.forge(&nowhere, "commit: forged");
    repo.forge(&blob, "commit: forged blob");
    let list = entries(&repo);
    // Git's own walk skips an entry whose object is gone without a word, so
    // in practice neither shows; should a build print one, it is never present
    // and never offered as something to recover.
    for entry in list
        .iter()
        .filter(|entry| entry.oid == nowhere || entry.oid == blob)
    {
        assert!(!entry.present);
        assert!(entry.lost);
    }
    assert_eq!(list[0].oid, initial);
    assert!(list.iter().all(|entry| entry.present || entry.lost));
    // And no branch can point at either: there is nothing to point at.
    assert_eq!(
        branch_from(&repo.path, "forged", &nowhere),
        Err(ReflogError::Missing(nowhere.clone()))
    );
    assert_eq!(
        branch_from(&repo.path, "forged", &blob),
        Err(ReflogError::Missing(blob.clone()))
    );
    assert!(!repo.attempt(&["rev-parse", "--verify", "--quiet", "refs/heads/forged"]));
    assert_eq!(repo.head(), initial);
    // The sentence names the commit.
    assert_eq!(
        ReflogError::Missing(nowhere.clone()).to_string(),
        format!(
            "The commit {nowhere} is no longer in this repository, so there is nothing to point a \
             branch at"
        )
    );
}

#[test]
fn an_empty_reflog_is_an_empty_list() {
    let repo = Repo::new();
    repo.write("c.txt", "c\n");
    repo.commit("second", &["c.txt"]);
    // A branch with no commit yet has no places `HEAD` has been.
    repo.git(&["checkout", "--quiet", "--orphan", "empty"]);
    assert!(reflog(&repo.path, 10).unwrap().is_empty());
    repo.checkout("main");
    // Neither does one whose log was expired.
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    assert!(reflog(&repo.path, 10).unwrap().is_empty());
    assert_eq!(repo.head().0, repo.git(&["rev-parse", "main"]));
}

#[test]
fn a_branch_is_not_made_from_a_bad_request() {
    let repo = Repo::new();
    let initial = repo.head();
    match branch_from(&repo.path, "main", &initial) {
        Err(ReflogError::Refusal(reason)) => {
            assert!(reason.contains("exists already"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    match branch_from(&repo.path, "bad name", &initial) {
        Err(ReflogError::Refusal(reason)) => {
            assert!(reason.contains("not a branch name"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    match branch_from(&repo.path, "fine", &CommitHash("abc123".into())) {
        Err(ReflogError::Refusal(reason)) => {
            assert!(reason.contains("not a full commit id"), "{reason}")
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(repo.head(), initial);
    assert_eq!(repo.branch(), "main");
    assert_eq!(repo.git(&["branch", "--list", "fine"]), "");
}
