//! Integration tests for the stash operations of the desktop client, all
//! against throwaway repositories on disk: the list as Git prints it, saving
//! the whole tree or only some paths under each option, applying and popping
//! an entry — cleanly, with the index restored, through a conflict and against
//! local changes in the way — dropping and renaming entries, what an entry
//! holds, and the one rule every operation keeps: an entry is its commit id,
//! so a stash another process pushes in between shifts no operation onto the
//! wrong entry.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    slice,
};

use pitui_core::{CommitHash, GitPath};
use pitui_git::desktop::{
    ChangeKind, FileChange,
    remote_ops::FailureKind,
    stash_ops::{
        self, ApplyOutcome, Deletion, PopReport, SaveOutcome, Stash, StashDetails, StashError,
        StashOptions, apply, details, list, patch, pop, rename, save,
    },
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

/// What a failure names instead of the arguments Git was given.
const APPLY_COMMAND: &str = "git stash apply [--index] <stash>";

/// A throwaway repository in `<temp>/repo` with two files committed on `main`
/// and no remote: stashes never leave the repository. The Git of the fixture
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
        repository.write("a.txt", "a\n");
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
            .env("GIT_TERMINAL_PROMPT", "0");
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
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Runs Git where a failure is part of the fixture, for example reading a
    /// ref that is meant to be gone.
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

    /// The porcelain status, leading spaces kept: they are the state.
    fn status(&self) -> String {
        let output = self
            .command(&self.path)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }

    /// The commit `refs/stash` points at, `None` while the list is empty.
    fn tip(&self) -> Option<CommitHash> {
        let output = self.attempt(&["rev-parse", "--verify", "--quiet", "refs/stash"]);
        (!output.stdout.is_empty())
            .then(|| CommitHash(String::from_utf8_lossy(&output.stdout).trim().to_string()))
    }

    /// The ids of the entries, newest first, as Git lists them.
    fn stashes(&self) -> Vec<CommitHash> {
        self.git(&["stash", "list", "--format=%H"])
            .lines()
            .map(|line| CommitHash(line.to_string()))
            .collect()
    }

    /// Puts every change back to `HEAD`; untracked files stay.
    fn restore(&self) {
        self.git(&["reset", "--quiet", "--hard", "HEAD"]);
    }

    /// [`Repo::restore`] and no untracked file left either.
    fn clean(&self) {
        self.restore();
        self.git(&["clean", "--quiet", "-f", "-d"]);
    }

    /// The parents of a commit, in Git's order.
    fn parents(&self, oid: &CommitHash) -> Vec<CommitHash> {
        self.git(&["rev-list", "--parents", "-1", &oid.0])
            .split_whitespace()
            .skip(1)
            .map(|oid| CommitHash(oid.to_string()))
            .collect()
    }
}

fn path(name: &str) -> GitPath {
    GitPath::from(name)
}

/// The entry a save made; the test fails when it saved nothing.
fn saved(outcome: SaveOutcome) -> Stash {
    match outcome {
        SaveOutcome::Saved(stash) => stash,
        SaveOutcome::NothingToSave => panic!("expected a stash to be saved"),
    }
}

/// Saves every change of the tree under `options`.
fn save_all(repo: &Repo, options: StashOptions) -> Stash {
    saved(save(&repo.path, None, &options).unwrap())
}

/// A stash of its own with `name` in its message and in the contents of its
/// `a.txt`: what an entry holds is known from its subject, and applying it
/// is told apart from every other entry by what comes back.
fn push(repo: &Repo, name: &str) -> Stash {
    repo.write("a.txt", &format!("change {name}\n"));
    save_all(
        repo,
        StashOptions {
            message: Some(name.to_string()),
            ..StashOptions::default()
        },
    )
}

fn paths_of(changes: &[FileChange]) -> Vec<String> {
    changes
        .iter()
        .map(|change| change.path.as_str().to_string())
        .collect()
}

fn oids(entries: &[Stash]) -> Vec<CommitHash> {
    entries.iter().map(|entry| entry.oid.clone()).collect()
}

fn missing(error: StashError, oid: &CommitHash) {
    assert_eq!(error, StashError::Missing(oid.clone()));
    assert_eq!(
        error.to_string(),
        format!("stash {} is no longer in the list.", oid.0)
    );
    assert_eq!(error.kind(), FailureKind::Other);
}

#[test]
fn the_list_is_empty_until_something_is_saved_and_newest_first_after() {
    let repo = Repo::new();
    assert!(list(&repo.path).unwrap().is_empty());

    repo.write("untracked.txt", "u\n");
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("b.txt", "unstaged\n");
    let with_untracked = save_all(
        &repo,
        StashOptions {
            message: Some("with untracked".to_string()),
            untracked: true,
            ..StashOptions::default()
        },
    );
    assert_eq!(repo.status(), "");

    repo.write("a.txt", "again\n");
    let plain = save_all(&repo, StashOptions::default());

    let entries = list(&repo.path).unwrap();
    assert_eq!(
        oids(&entries),
        [plain.oid.clone(), with_untracked.oid.clone()]
    );
    assert_eq!(
        (entries[0].index, entries[0].selector.as_str()),
        (0, "stash@{0}")
    );
    assert_eq!(
        entries[0].subject,
        format!("WIP on main: {} initial", &repo.head().0[..7])
    );
    assert_eq!(
        (entries[1].index, entries[1].selector.as_str()),
        (1, "stash@{1}")
    );
    assert_eq!(entries[1].subject, "On main: with untracked");
    for entry in &entries {
        // Git's own date format, `YYYY-MM-DD HH:MM:SS +HHMM`, in the zone of
        // the commit.
        assert!(
            entry.when.len() == 25
                && entry.when.as_bytes()[10] == b' '
                && entry.when.as_bytes()[19] == b' '
                && matches!(entry.when.as_bytes()[20], b'+' | b'-'),
            "{}",
            entry.when
        );
        assert_eq!(entry.base, repo.head());
        assert!(entry.index_commit.is_some());
    }
    // The third parent is there exactly when untracked files were saved, and
    // the second holds what was staged.
    assert_eq!(entries[0].untracked_commit, None);
    assert_eq!(repo.parents(&entries[0].oid).len(), 2);
    let untracked_commit = entries[1].untracked_commit.clone().unwrap();
    let parents = repo.parents(&entries[1].oid);
    assert_eq!(parents.len(), 3);
    assert_eq!(untracked_commit, parents[2]);
    assert_eq!(entries[1].index_commit.clone().unwrap(), parents[1]);
    assert_eq!(repo.stashes(), [plain.oid, with_untracked.oid]);
}

#[test]
fn a_whole_tree_save_takes_staged_and_unstaged_changes_and_the_options_say_what_stays() {
    let repo = Repo::new();
    repo.write("untracked.txt", "u\n");
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("b.txt", "unstaged\n");

    // Without `untracked` the untracked file stays on disk; the rest is gone.
    let stash = save_all(&repo, StashOptions::default());
    assert_eq!(repo.status(), "?? untracked.txt");
    assert_eq!(
        (repo.read("a.txt").as_str(), repo.read("b.txt").as_str()),
        ("a\n", "b\n")
    );

    // Without the index restored, the staged change lands in the working tree.
    assert_eq!(
        apply(&repo.path, &stash.oid, false).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(repo.read("a.txt"), "staged\n");
    assert_eq!(repo.status(), " M a.txt\n M b.txt\n?? untracked.txt");
    repo.restore();

    // With it, the staged change is staged again.
    assert_eq!(
        apply(&repo.path, &stash.oid, true).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(repo.status(), "M  a.txt\n M b.txt\n?? untracked.txt");
    // Applying is not popping: the entry is still there.
    assert_eq!(repo.stashes(), slice::from_ref(&stash.oid));
    repo.restore();

    // `keep_index`: what was staged stays staged, and the entry holds it too.
    // The message makes this entry its own commit: the state is the first
    // entry's, and the same state saved again within the second is a case of
    // its own below.
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("b.txt", "unstaged\n");
    let kept = save_all(
        &repo,
        StashOptions {
            keep_index: true,
            message: Some("kept".to_string()),
            ..StashOptions::default()
        },
    );
    assert_eq!(repo.status(), "M  a.txt\n?? untracked.txt");
    let StashDetails { worktree, .. } = details(&repo.path, &kept).unwrap();
    assert_eq!(paths_of(&worktree), ["a.txt", "b.txt"]);
    repo.clean();

    // `untracked`: the untracked file goes into the entry and leaves the disk,
    // and comes back with the entry.
    repo.write("untracked.txt", "u\n");
    repo.write("a.txt", "staged\n");
    let with_untracked = save_all(
        &repo,
        StashOptions {
            untracked: true,
            ..StashOptions::default()
        },
    );
    assert_eq!(repo.status(), "");
    assert!(!repo.exists("untracked.txt"));
    assert_eq!(
        apply(&repo.path, &with_untracked.oid, false).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(repo.read("untracked.txt"), "u\n");
    assert_eq!(repo.status(), " M a.txt\n?? untracked.txt");

    // An untracked file of the entry that exists on disk is neither a conflict
    // nor a refusal about local changes: Git applies the tracked changes, then
    // says it could not restore the untracked ones, and the entry stays.
    repo.restore();
    repo.write("untracked.txt", "in the way\n");
    let error = apply(&repo.path, &with_untracked.oid, false).unwrap_err();
    let StashError::Git(failure) = &error else {
        panic!("expected a Git failure, got {error:?}")
    };
    assert_eq!(failure.command, APPLY_COMMAND);
    assert!(
        failure
            .stderr
            .contains("could not restore untracked files from stash"),
        "{}",
        failure.stderr
    );
    assert_eq!(repo.read("untracked.txt"), "in the way\n");
    assert_eq!(repo.read("a.txt"), "staged\n");
    assert_eq!(
        repo.stashes(),
        [with_untracked.oid.clone(), kept.oid, stash.oid]
    );
}

#[test]
fn a_partial_save_takes_only_the_listed_paths_and_a_bad_path_never_reaches_git() {
    let repo = Repo::new();
    repo.write("a.txt", "one\n");
    repo.write("b.txt", "two\n");

    let stash = saved(save(&repo.path, Some(&[path("a.txt")]), &StashOptions::default()).unwrap());
    assert_eq!(repo.status(), " M b.txt");
    assert_eq!(repo.read("a.txt"), "a\n");
    let StashDetails { worktree, .. } = details(&repo.path, &stash).unwrap();
    assert_eq!(paths_of(&worktree), ["a.txt"]);
    let tip = repo.tip();

    // A path that must not reach Git refuses the whole request before Git runs,
    // with the reason of `check_paths`.
    let error = save(
        &repo.path,
        Some(&[path("b.txt"), path("../a.txt")]),
        &StashOptions::default(),
    )
    .unwrap_err();
    let StashError::Options(reason) = &error else {
        panic!("expected a refusal before Git, got {error:?}")
    };
    assert!(
        reason.starts_with("\"../a.txt\" contains a `..` component"),
        "{reason}"
    );
    assert!(reason.ends_with("no Git command was run"), "{reason}");
    assert!(!reason.contains("b.txt"));
    assert_eq!(error.kind(), FailureKind::Other);

    // So does a partial stash without any path.
    match save(&repo.path, Some(&[]), &StashOptions::default()).unwrap_err() {
        StashError::Options(reason) => assert!(reason.contains("No path was selected"), "{reason}"),
        other => panic!("expected a refusal before Git, got {other:?}"),
    }

    // And `keep_index` with `staged_only`.
    match save(
        &repo.path,
        None,
        &StashOptions {
            keep_index: true,
            staged_only: true,
            ..StashOptions::default()
        },
    )
    .unwrap_err()
    {
        StashError::Options(reason) => {
            assert!(
                reason.contains("keep the index and take only what is staged"),
                "{reason}"
            )
        }
        other => panic!("expected a refusal before Git, got {other:?}"),
    }

    assert_eq!(repo.tip(), tip);
    assert_eq!(repo.status(), " M b.txt");
}

#[test]
fn a_staged_only_save_takes_what_is_staged_and_leaves_the_rest() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("b.txt", "unstaged\n");
    let stash = save_all(
        &repo,
        StashOptions {
            staged_only: true,
            ..StashOptions::default()
        },
    );
    // Git puts the staged file back to `HEAD`; the unstaged change is where it
    // was.
    assert_eq!(repo.status(), " M b.txt");
    assert_eq!(repo.read("a.txt"), "a\n");
    let held = details(&repo.path, &stash).unwrap();
    assert_eq!(paths_of(&held.worktree), ["a.txt"]);
    assert_eq!(paths_of(&held.staged), ["a.txt"]);
    assert!(held.worktree[0].kind == ChangeKind::Modified);

    // A staged file with unstaged changes beyond the staged ones: Git makes
    // the entry, then cannot revert the working tree and says so. The entry is
    // reported as saved, and the working tree still holds everything.
    repo.clean();
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("a.txt", "further\n");
    let again = save_all(
        &repo,
        StashOptions {
            staged_only: true,
            message: Some("beyond".to_string()),
            ..StashOptions::default()
        },
    );
    assert_eq!(repo.status(), "MM a.txt");
    assert_eq!(repo.read("a.txt"), "further\n");
    assert_eq!(repo.stashes(), [again.oid.clone(), stash.oid]);
    let StashDetails { staged, .. } = details(&repo.path, &again).unwrap();
    assert_eq!(paths_of(&staged), ["a.txt"]);
}

/// Waits until the clock is just past a second boundary, so that what the
/// test does next — a handful of Git commands — most likely falls into one
/// second. Git stamps commits with the second only, so two commits of the same
/// content, message and parents made in that window are the same commit;
/// whether the clock and the machine's load grant that is not the test's to
/// say, so a test using this checks both outcomes.
fn just_past_a_second_boundary() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let gone = now.subsec_millis();
    if gone >= 250 {
        std::thread::sleep(std::time::Duration::from_millis(
            u64::from(1000 - gone) + 10,
        ));
    }
}

#[test]
fn the_same_state_saved_again_within_the_second_is_reported_with_the_entry_that_holds_it() {
    // The commit `git stash push` makes is its trees, its parents, its message
    // and the second it was made in: the same state saved twice in one second
    // is the commit `refs/stash` points at, which Git stores again without a
    // new entry while saying it saved. The save is reported with that entry,
    // and the working tree was put back as for any save.
    let repo = Repo::new();
    repo.write("a.txt", "same\n");
    just_past_a_second_boundary();
    let whole = save_all(&repo, StashOptions::default());
    repo.write("a.txt", "same\n");
    let again = save_all(&repo, StashOptions::default());
    // Git added no entry when both saves made the same commit, and the top
    // entry is what the second save is reported with.
    let mut listed = vec![whole.oid.clone()];
    if again.oid != whole.oid {
        listed.insert(0, again.oid.clone());
    }
    assert_eq!(repo.stashes(), listed);
    assert_eq!(repo.read("a.txt"), "a\n");
    assert_eq!(repo.status(), "");

    // A staged-only save Git cannot put back is reported the same way: the
    // entry holds the staged state, the working tree keeps the rest.
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("a.txt", "further\n");
    just_past_a_second_boundary();
    let staged = save_all(
        &repo,
        StashOptions {
            staged_only: true,
            ..StashOptions::default()
        },
    );
    let staged_again = save_all(
        &repo,
        StashOptions {
            staged_only: true,
            ..StashOptions::default()
        },
    );
    if staged_again.oid != staged.oid {
        listed.insert(0, staged.oid.clone());
    }
    listed.insert(0, staged_again.oid.clone());
    assert_eq!(repo.stashes(), listed);
    assert_eq!(repo.status(), "MM a.txt");
    assert_eq!(repo.read("a.txt"), "further\n");
}

#[test]
fn nothing_to_save_is_reported_on_a_clean_tree_and_for_a_pathspec_without_changes() {
    let repo = Repo::new();
    assert_eq!(
        save(&repo.path, None, &StashOptions::default()).unwrap(),
        SaveOutcome::NothingToSave
    );
    assert_eq!(repo.tip(), None);

    // A pathspec that names nothing changed saves nothing and leaves the rest.
    repo.write("a.txt", "changed\n");
    assert_eq!(
        save(&repo.path, Some(&[path("b.txt")]), &StashOptions::default()).unwrap(),
        SaveOutcome::NothingToSave
    );
    assert_eq!(repo.tip(), None);
    assert_eq!(repo.status(), " M a.txt");

    // An untracked file alone is nothing to save without `untracked`…
    repo.restore();
    repo.write("new.txt", "n\n");
    assert_eq!(
        save(&repo.path, None, &StashOptions::default()).unwrap(),
        SaveOutcome::NothingToSave
    );
    // …and is saved with it.
    let stash = save_all(
        &repo,
        StashOptions {
            untracked: true,
            ..StashOptions::default()
        },
    );
    assert_eq!(repo.status(), "");
    assert!(stash.untracked_commit.is_some());
}

#[test]
fn apply_restores_the_index_and_reports_a_conflict_with_the_entry_kept() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("b.txt", "saved\n");
    let stash = save_all(&repo, StashOptions::default());
    assert_eq!(repo.status(), "");

    assert_eq!(
        apply(&repo.path, &stash.oid, true).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(repo.status(), "M  a.txt\n M b.txt");

    // The same line changed on both sides: a conflict, by the unmerged paths,
    // and the entry stays. Git leaves the path that merged cleanly staged,
    // with or without the index asked for.
    repo.clean();
    repo.write("b.txt", "committed\n");
    repo.commit("moved on", &["b.txt"]);
    assert_eq!(
        apply(&repo.path, &stash.oid, false).unwrap(),
        ApplyOutcome::Conflict {
            paths: vec![path("b.txt")]
        }
    );
    assert_eq!(repo.status(), "M  a.txt\nUU b.txt");
    assert_eq!(repo.read("a.txt"), "staged\n");
    assert_eq!(repo.stashes(), slice::from_ref(&stash.oid));

    repo.clean();
    assert_eq!(
        apply(&repo.path, &stash.oid, true).unwrap(),
        ApplyOutcome::Conflict {
            paths: vec![path("b.txt")]
        }
    );
    assert_eq!(repo.status(), "M  a.txt\nUU b.txt");
    assert_eq!(repo.stashes(), slice::from_ref(&stash.oid));

    // Several paths at once, each once.
    repo.clean();
    repo.write("a.txt", "committed too\n");
    repo.commit("a moved on as well", &["a.txt"]);
    assert_eq!(
        apply(&repo.path, &stash.oid, false).unwrap(),
        ApplyOutcome::Conflict {
            paths: vec![path("a.txt"), path("b.txt")]
        }
    );
    assert_eq!(repo.status(), "UU a.txt\nUU b.txt");
}

#[test]
fn local_changes_in_the_way_are_a_refusal_that_changes_nothing() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("b.txt", "saved\n");
    let first = save_all(&repo, StashOptions::default());

    repo.write("b.txt", "local\n");
    let before = repo.status();
    assert_eq!(
        apply(&repo.path, &first.oid, false).unwrap(),
        ApplyOutcome::WouldOverwrite {
            paths: vec![path("b.txt")]
        }
    );
    assert_eq!(repo.status(), before);
    assert_eq!(repo.read("a.txt"), "a\n");
    assert_eq!(repo.stashes(), slice::from_ref(&first.oid));

    // The same with the index asked for.
    assert_eq!(
        apply(&repo.path, &first.oid, true).unwrap(),
        ApplyOutcome::WouldOverwrite {
            paths: vec![path("b.txt")]
        }
    );
    assert_eq!(repo.status(), before);

    // Several paths, each once, in Git's order.
    repo.write("sub/c.txt", "c\n");
    repo.commit("c", &["sub/c.txt"]);
    let second = {
        repo.write("b.txt", "saved\n");
        repo.write("sub/c.txt", "saved\n");
        save_all(&repo, StashOptions::default())
    };
    repo.write("b.txt", "local\n");
    repo.write("sub/c.txt", "local\n");
    assert_eq!(
        apply(&repo.path, &second.oid, false).unwrap(),
        ApplyOutcome::WouldOverwrite {
            paths: vec![path("b.txt"), path("sub/c.txt")]
        }
    );
    assert_eq!(repo.read("sub/c.txt"), "local\n");

    // An index Git cannot restore is Git's failure: nothing changed, and it
    // is neither a conflict nor a refusal about local changes. The entry
    // holds a staged change on a line the branch has moved past since.
    repo.clean();
    repo.write("a.txt", "one\ntwo\n");
    repo.commit("two lines", &["a.txt"]);
    repo.write("a.txt", "ONE\ntwo\n");
    repo.stage(&["a.txt"]);
    let staged = save_all(&repo, StashOptions::default());
    repo.write("a.txt", "one\nTWO\n");
    repo.commit("the second line moved", &["a.txt"]);
    assert!(matches!(
        apply(&repo.path, &staged.oid, true).unwrap_err(),
        StashError::Git(ref failure) if failure.command == APPLY_COMMAND
            && failure.stderr.contains("conflicts in index")
    ));
    assert_eq!(repo.status(), "");
    assert_eq!(repo.read("a.txt"), "one\nTWO\n");
    assert_eq!(
        repo.stashes(),
        [staged.oid.clone(), second.oid.clone(), first.oid.clone()]
    );
}

#[test]
fn pop_drops_after_a_clean_apply_and_keeps_the_entry_on_a_conflict() {
    let repo = Repo::new();
    let stash = push(&repo, "saved");
    repo.write("a.txt", "committed\n");
    repo.commit("moved on", &["a.txt"]);

    assert_eq!(
        pop(&repo.path, &stash.oid, false).unwrap(),
        PopReport {
            outcome: ApplyOutcome::Conflict {
                paths: vec![path("a.txt")]
            },
            dropped: false
        }
    );
    assert_eq!(repo.stashes(), slice::from_ref(&stash.oid));
    repo.clean();

    // A fresh entry on top of the moved branch applies cleanly and is dropped.
    repo.write("b.txt", "popped\n");
    let popped = push(&repo, "to pop");
    assert_eq!(repo.stashes(), [popped.oid.clone(), stash.oid.clone()]);
    assert_eq!(
        pop(&repo.path, &popped.oid, false).unwrap(),
        PopReport {
            outcome: ApplyOutcome::Applied,
            dropped: true
        }
    );
    assert_eq!(repo.read("b.txt"), "popped\n");
    assert_eq!(repo.stashes(), slice::from_ref(&stash.oid));
    // The remaining entry is the one that was below, renumbered.
    let entries = list(&repo.path).unwrap();
    assert_eq!((entries[0].oid.clone(), entries[0].index), (stash.oid, 0));
}

#[test]
fn drop_removes_the_named_entries_in_order_and_reports_one_that_is_gone() {
    let repo = Repo::new();
    let a = push(&repo, "a");
    let b = push(&repo, "b");
    let c = push(&repo, "c");
    assert_eq!(
        repo.stashes(),
        [c.oid.clone(), b.oid.clone(), a.oid.clone()]
    );

    let stranger = CommitHash("f".repeat(40));
    assert_eq!(
        stash_ops::drop(
            &repo.path,
            &[a.oid.clone(), stranger.clone(), c.oid.clone()]
        )
        .unwrap(),
        [Deletion::Dropped, Deletion::Missing, Deletion::Dropped]
    );
    let left = list(&repo.path).unwrap();
    assert_eq!(oids(&left), slice::from_ref(&b.oid));
    assert_eq!((left[0].index, left[0].selector.as_str()), (0, "stash@{0}"));

    // The same id twice: the second one finds nothing.
    assert_eq!(
        stash_ops::drop(&repo.path, &[b.oid.clone(), b.oid.clone()]).unwrap(),
        [Deletion::Dropped, Deletion::Missing]
    );
    assert_eq!(repo.tip(), None);
    assert_eq!(
        repo.git(&["stash", "list"]),
        "",
        "the reflog is gone with the last entry"
    );
    assert!(stash_ops::drop(&repo.path, &[]).unwrap().is_empty());
}

#[test]
fn an_entry_is_its_id_even_when_another_process_pushes_a_stash_in_between() {
    let repo = Repo::new();
    let a = push(&repo, "a");
    let b = push(&repo, "b");
    let c = push(&repo, "c");
    let before = list(&repo.path).unwrap();
    assert_eq!(oids(&before), [c.oid.clone(), b.oid.clone(), a.oid.clone()]);
    assert_eq!(
        before.iter().map(|entry| entry.index).collect::<Vec<_>>(),
        [0, 1, 2]
    );

    // Another process pushes a stash: every number shifts.
    repo.write("a.txt", "from elsewhere\n");
    let output = repo
        .command(&repo.path)
        .args(["stash", "push", "--quiet", "-m", "from elsewhere"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let foreign = CommitHash(repo.git(&["rev-parse", "refs/stash"]));
    let shifted = list(&repo.path).unwrap();
    assert_eq!(
        oids(&shifted),
        [foreign.clone(), c.oid.clone(), b.oid.clone(), a.oid.clone()]
    );
    assert_eq!(
        shifted.iter().map(|entry| entry.index).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(shifted[3].selector, "stash@{3}");

    // The bottom one, applied by the id it had all along, is the one that
    // comes back.
    repo.clean();
    assert_eq!(
        apply(&repo.path, &a.oid, false).unwrap(),
        ApplyOutcome::Applied
    );
    assert_eq!(repo.read("a.txt"), "change a\n");
    repo.clean();

    // Dropped by the same id, it alone goes, and everything else stays.
    assert_eq!(
        stash_ops::drop(&repo.path, slice::from_ref(&a.oid)).unwrap(),
        [Deletion::Dropped]
    );
    let after = list(&repo.path).unwrap();
    assert_eq!(
        oids(&after),
        [foreign.clone(), c.oid.clone(), b.oid.clone()]
    );
    assert_eq!(
        after.iter().map(|entry| entry.index).collect::<Vec<_>>(),
        [0, 1, 2]
    );

    // Renamed by the id of the entry that is no longer at the number it had
    // when the caller listed it, and then popped by the same id: both find
    // that entry and no other.
    let renamed = rename(&repo.path, &c.oid, "still the same entry").unwrap();
    assert_eq!(renamed.oid, c.oid);
    assert_eq!(renamed.subject, "still the same entry");
    assert_eq!(list(&repo.path).unwrap()[0].oid, c.oid);
    assert_eq!(
        pop(&repo.path, &c.oid, false).unwrap(),
        PopReport {
            outcome: ApplyOutcome::Applied,
            dropped: true
        }
    );
    assert_eq!(repo.read("a.txt"), "change c\n");
    assert_eq!(repo.stashes(), [foreign, b.oid.clone()]);
}

#[test]
fn rename_keeps_the_id_gives_a_new_subject_and_moves_the_entry_to_the_top() {
    let repo = Repo::new();
    let a = push(&repo, "a");
    let b = push(&repo, "b");

    let renamed = rename(&repo.path, &a.oid, "renamed -- \"quoted\"\nsecond line").unwrap();
    assert_eq!(renamed.oid, a.oid);
    assert_eq!((renamed.index, renamed.selector.as_str()), (0, "stash@{0}"));
    // Git folds the newline of the message into a space.
    assert_eq!(renamed.subject, "renamed -- \"quoted\" second line");
    assert_eq!(renamed.base, a.base);
    assert_eq!(renamed.index_commit, a.index_commit);

    // The old entry is gone and the other one is untouched below it.
    let entries = list(&repo.path).unwrap();
    assert_eq!(oids(&entries), [a.oid.clone(), b.oid.clone()]);
    assert_eq!(entries[1].subject, "On main: b");
    assert_eq!(repo.stashes(), [a.oid.clone(), b.oid.clone()]);

    // An empty or whitespace message is refused before Git runs.
    for message in ["", "   ", "\n\t"] {
        match rename(&repo.path, &a.oid, message).unwrap_err() {
            StashError::Options(reason) => assert!(reason.contains("empty"), "{reason}"),
            other => panic!("expected a refusal before Git, got {other:?}"),
        }
    }
    assert_eq!(repo.stashes(), [a.oid.clone(), b.oid.clone()]);

    // The entry at the top: Git gives `refs/stash` no new entry for the commit
    // it points at, so the entry is dropped before it is recorded again — and
    // lands where it was, under the new name, with nothing else changed.
    let top = rename(&repo.path, &a.oid, "renamed again").unwrap();
    assert_eq!(
        (top.oid.clone(), top.subject.as_str()),
        (a.oid.clone(), "renamed again")
    );
    let entries = list(&repo.path).unwrap();
    assert_eq!(oids(&entries), [a.oid.clone(), b.oid.clone()]);
    assert_eq!(entries[1].subject, "On main: b");

    // The same when it is the only entry: the ref goes and comes back.
    stash_ops::drop(&repo.path, slice::from_ref(&b.oid)).unwrap();
    assert_eq!(repo.tip(), Some(a.oid.clone()));
    let only = rename(&repo.path, &a.oid, "the only one").unwrap();
    assert_eq!(only.subject, "the only one");
    assert_eq!((only.index, only.selector.as_str()), (0, "stash@{0}"));
    assert_eq!(repo.stashes(), slice::from_ref(&a.oid));
    assert_eq!(repo.tip(), Some(a.oid.clone()));
    assert_eq!(repo.git(&["stash", "list"]), "stash@{0}: the only one");
}

#[test]
fn details_and_patch_show_what_an_entry_holds() {
    let repo = Repo::new();
    repo.write("a.txt", "staged\n");
    repo.stage(&["a.txt"]);
    repo.write("b.txt", "unstaged\n");
    repo.write("untracked.txt", "u\n");
    let stash = save_all(
        &repo,
        StashOptions {
            untracked: true,
            ..StashOptions::default()
        },
    );
    let StashDetails {
        worktree,
        staged,
        untracked,
    } = details(&repo.path, &stash).unwrap();
    assert_eq!(paths_of(&worktree), ["a.txt", "b.txt"]);
    assert!(
        worktree
            .iter()
            .all(|change| change.kind == ChangeKind::Modified && change.old_path.is_none())
    );
    assert_eq!(paths_of(&staged), ["a.txt"]);
    assert_eq!(untracked, vec![path("untracked.txt")]);

    let text = patch(&repo.path, &stash, false).unwrap();
    assert!(text.contains("+++ b/a.txt"), "{text}");
    assert!(text.contains("+++ b/b.txt"), "{text}");
    assert!(!text.contains("untracked.txt"), "{text}");
    let with_untracked = patch(&repo.path, &stash, true).unwrap();
    assert!(
        with_untracked.contains("+++ b/untracked.txt"),
        "{with_untracked}"
    );
    assert!(with_untracked.contains("+u\n"), "{with_untracked}");

    // An entry saved without untracked files: the flag adds nothing.
    repo.clean();
    repo.write("a.txt", "again\n");
    let plain = save_all(&repo, StashOptions::default());
    let details = details(&repo.path, &plain).unwrap();
    assert_eq!(paths_of(&details.worktree), ["a.txt"]);
    assert!(details.staged.is_empty());
    assert!(details.untracked.is_empty());
    assert!(
        !patch(&repo.path, &plain, true)
            .unwrap()
            .contains("untracked.txt")
    );
}

#[test]
fn an_id_that_is_not_in_the_list_is_missing_and_nothing_runs() {
    let repo = Repo::new();
    let stash = push(&repo, "kept");
    let tip = repo.tip();
    // A real commit of the repository that is not a stash, a well-formed id
    // nothing has, and a string that is no id at all.
    for oid in [
        repo.head(),
        CommitHash("0".repeat(40)),
        CommitHash("--force".into()),
    ] {
        missing(apply(&repo.path, &oid, false).unwrap_err(), &oid);
        missing(pop(&repo.path, &oid, true).unwrap_err(), &oid);
        // Dropping is the one operation that reports instead of failing, so
        // that the rest of a batch is still dropped.
        assert_eq!(
            stash_ops::drop(&repo.path, slice::from_ref(&oid)).unwrap(),
            [Deletion::Missing]
        );
        missing(rename(&repo.path, &oid, "new").unwrap_err(), &oid);
        let entry = Stash {
            oid: oid.clone(),
            ..stash.clone()
        };
        missing(details(&repo.path, &entry).unwrap_err(), &oid);
        missing(patch(&repo.path, &entry, false).unwrap_err(), &oid);
    }
    assert_eq!(repo.tip(), tip);
    assert_eq!(repo.stashes(), slice::from_ref(&stash.oid));
    assert_eq!(repo.status(), "");
}
