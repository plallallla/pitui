//! Integration tests for the branch and tag operations of the desktop client:
//! the upstream state the sidebar lists, creating, renaming and deleting
//! branches, switching with local changes carried or stashed, setting an
//! upstream, and creating, reading and deleting tags — all against throwaway
//! repositories with a bare `origin` of their own, so every upstream state is
//! one Git itself computed from a remote that really has, or lacks, the branch.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::CommitHash;
use pitui_git::GitFailure;
use pitui_git::desktop::{
    BranchState, Changes, Deletion, RefError, Restore, Start, SwitchError, SwitchReport,
    SwitchTarget, TagDetails, Track, Which, branch_exists, branch_states, check_name,
    create_branch, create_tag, delete_branches, delete_tags, rename_branch, set_upstream, switch,
    tag_details, tag_exists, unset_upstream,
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

/// A throwaway repository in `<temp>/repo` with a bare `origin` next to it in
/// `<temp>/origin.git`, set up as its remote: pushes and fetches stay on disk,
/// and every upstream state below is one Git computed from a remote-tracking
/// ref. The Git of the fixture runs with an empty configuration of its own;
/// the boundary under test runs with this process's, so the repository
/// configures what a host could otherwise decide — line endings, signing,
/// identity.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    origin: PathBuf,
    path: PathBuf,
}

impl Repo {
    /// A repository on `main` without any commit and without a remote.
    fn unborn() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("gitconfig");
        fs::write(&config, "").unwrap();
        let origin = temp.path().join("origin.git");
        let path = temp.path().join("repo");
        fs::create_dir_all(&path).unwrap();
        let repository = Self {
            _temp: temp,
            config,
            origin,
            path,
        };
        repository.git(&["init", "--quiet", "-b", "main"]);
        // The files a test writes are the same bytes everywhere, so a fixture
        // reads back identically on macOS and on Windows.
        repository.git(&["config", "core.autocrlf", "false"]);
        repository.git(&["config", "user.name", AUTHOR]);
        repository.git(&["config", "user.email", EMAIL]);
        // The boundary under test signs nothing, but it runs Git with the
        // host's configuration, where `tag.gpgsign` would ask for a key.
        repository.git(&["config", "tag.gpgsign", "false"]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository
    }

    /// [`Repo::unborn`] with a bare `origin` as its remote and one commit on
    /// `main`, pushed and set up as the upstream of `main`.
    fn cloned() -> Self {
        let repository = Self::unborn();
        // The bare repository is made next to the clone and named to Git,
        // since it is Git that creates the directory.
        let base = repository._temp.path().to_path_buf();
        let origin = repository.origin.to_string_lossy().to_string();
        repository.git_in(&base, &["init", "--quiet", "--bare", "-b", "main", &origin]);
        repository.git(&["remote", "add", "origin", &origin]);
        repository.write("a.txt", "a\n");
        repository.commit("initial", &["a.txt"]);
        repository.git(&["push", "--quiet", "--set-upstream", "origin", "main"]);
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

    fn git_in(&self, directory: &Path, args: &[&str]) -> String {
        let output = self
            .command(directory)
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

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.path, args)
    }

    /// Runs Git where a failure is part of the fixture, for example reading a
    /// ref that is meant to be gone.
    fn attempt(&self, args: &[&str]) -> Output {
        self.command(&self.path).args(args).output().unwrap()
    }

    /// The commit a ref on the origin points at, `None` when it has no such
    /// ref: what a remote-tracking deletion must leave alone.
    fn on_origin(&self, r#ref: &str) -> Option<String> {
        let output = self
            .command(&self.origin)
            .args(["rev-parse", "--verify", "--quiet", r#ref])
            .output()
            .unwrap();
        (!output.stdout.is_empty())
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    /// A fixture commit of the files named, with the identity of the repository.
    fn commit(&self, message: &str, paths: &[&str]) -> CommitHash {
        let mut add = vec!["add", "--"];
        add.extend_from_slice(paths);
        self.git(&add);
        self.git(&["commit", "--quiet", "-m", message]);
        self.head()
    }

    /// The full object id of `HEAD`.
    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    /// The commit a ref points at.
    fn oid_of(&self, r#ref: &str) -> CommitHash {
        CommitHash(self.git(&["rev-parse", r#ref]))
    }

    /// The short name of the current branch.
    fn current_branch(&self) -> String {
        self.git(&["symbolic-ref", "--quiet", "--short", "HEAD"])
    }

    /// Whether `HEAD` is detached.
    fn detached(&self) -> bool {
        !self
            .attempt(&["symbolic-ref", "--quiet", "HEAD"])
            .status
            .success()
    }

    /// The contents of a file of the working tree.
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    /// A linked worktree at `<temp>/<name>` with `branch` checked out in it.
    fn worktree(&self, name: &str, branch: &str) -> PathBuf {
        let path = self._temp.path().join(name);
        let location = path.to_string_lossy().to_string();
        self.git(&["worktree", "add", "--quiet", &location, branch]);
        path
    }
}

/// The state of one local branch, as the sidebar reads it.
fn state(root: &Path, name: &str) -> BranchState {
    branch_states(root)
        .unwrap()
        .into_iter()
        .find(|state| state.name == name)
        .unwrap_or_else(|| panic!("no local branch called {name}"))
}

/// The Git failure inside a `RefError`, for the refusals that are Git's own;
/// the test fails naming what came back instead.
fn git_refusal(error: &RefError) -> &GitFailure {
    let RefError::Git(failure) = error else {
        panic!("expected a Git failure, got {error:?}")
    };
    failure
}

/// Paths are compared the way the file system spells them: Git reports the
/// real path of a worktree, macOS temp directories sit behind a symlink, and
/// Windows canonical paths carry a prefix of their own.
fn same_path(left: Option<&Path>, right: &Path) -> bool {
    match (
        left.and_then(|left| fs::canonicalize(left).ok()),
        fs::canonicalize(right),
    ) {
        (Some(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[test]
fn a_branch_without_an_upstream_has_none_and_names_its_worktree_when_checked_out() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);
    let states = branch_states(&repository.path).unwrap();

    // Git lists branches in ref name order.
    assert_eq!(
        states
            .iter()
            .map(|state| state.name.as_str())
            .collect::<Vec<_>>(),
        ["main", "topic"]
    );
    let main = &states[0];
    assert_eq!(main.full_ref, "refs/heads/main");
    assert_eq!(main.head, repository.head());
    assert_eq!(main.upstream.as_deref(), Some("refs/remotes/origin/main"));
    assert_eq!(main.track, Track::UpToDate);
    assert!(same_path(main.worktree.as_deref(), &repository.path));
    let topic = &states[1];
    assert_eq!(topic.upstream, None);
    assert_eq!(topic.track, Track::None);
    assert_eq!(topic.worktree, None);
}

#[test]
fn a_branch_with_commits_of_its_own_is_ahead_by_that_many() {
    let repository = Repo::cloned();
    repository.write("b.txt", "b\n");
    repository.commit("second", &["b.txt"]);
    repository.write("c.txt", "c\n");
    let head = repository.commit("third", &["c.txt"]);

    let main = state(&repository.path, "main");
    assert_eq!(main.track, Track::Ahead(2));
    assert_eq!(main.head, head);
}

#[test]
fn a_branch_the_origin_moved_past_is_behind() {
    let repository = Repo::cloned();
    repository.write("b.txt", "b\n");
    repository.commit("second", &["b.txt"]);
    repository.git(&["push", "--quiet", "origin", "main"]);
    // The push moved the remote-tracking ref; the local branch is put behind it.
    repository.git(&["reset", "--hard", "HEAD~1"]);

    assert_eq!(state(&repository.path, "main").track, Track::Behind(1));
}

#[test]
fn a_branch_that_moved_on_both_sides_is_diverged() {
    let repository = Repo::cloned();
    repository.write("b.txt", "b\n");
    repository.commit("second", &["b.txt"]);
    repository.git(&["push", "--quiet", "origin", "main"]);
    repository.git(&["reset", "--hard", "HEAD~1"]);
    repository.write("c.txt", "c\n");
    repository.commit("other", &["c.txt"]);

    assert_eq!(
        state(&repository.path, "main").track,
        Track::Diverged {
            ahead: 1,
            behind: 1
        }
    );
}

#[test]
fn a_branch_whose_upstream_was_deleted_on_the_origin_is_gone() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "doomed"]);
    repository.write("d.txt", "d\n");
    repository.commit("on doomed", &["d.txt"]);
    repository.git(&["push", "--quiet", "--set-upstream", "origin", "doomed"]);
    repository.git(&["checkout", "--quiet", "main"]);
    repository.git(&["push", "--quiet", "origin", ":doomed"]);
    repository.git(&["fetch", "--quiet", "--prune", "origin"]);

    let doomed = state(&repository.path, "doomed");
    assert_eq!(doomed.track, Track::Gone);
    // The upstream is still the one configured, so the sidebar can name it.
    assert_eq!(
        doomed.upstream.as_deref(),
        Some("refs/remotes/origin/doomed")
    );
}

#[test]
fn a_branch_checked_out_in_a_linked_worktree_names_that_worktree() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);
    let worktree = repository.worktree("wt", "topic");

    let topic = state(&repository.path, "topic");
    assert!(same_path(topic.worktree.as_deref(), &worktree));
    // The branch of this worktree names this worktree, and no other.
    assert!(same_path(
        state(&repository.path, "main").worktree.as_deref(),
        &repository.path
    ));
}

#[test]
fn a_branch_name_with_slashes_keeps_its_short_name() {
    let repository = Repo::cloned();
    create_branch(&repository.path, "feature/x/y", &Start::Head, false).unwrap();

    let feature = state(&repository.path, "feature/x/y");
    assert_eq!(feature.name, "feature/x/y");
    assert_eq!(feature.full_ref, "refs/heads/feature/x/y");
}

#[test]
fn check_name_refuses_what_git_refuses_with_its_own_sentence() {
    let repository = Repo::cloned();
    check_name(&repository.path, "feature/x").unwrap();
    check_name(&repository.path, "v1.0").unwrap();
    for (name, reason) in [
        ("-x", "'-x' is not a valid branch name"),
        ("a..b", "'a..b' is not a valid branch name"),
        ("a b", "'a b' is not a valid branch name"),
        (".x", "'.x' is not a valid branch name"),
        ("x/", "'x/' is not a valid branch name"),
        ("a//b", "'a//b' is not a valid branch name"),
        ("x.lock", "'x.lock' is not a valid branch name"),
        ("HEAD", "'HEAD' is not a valid branch name"),
    ] {
        assert_eq!(
            check_name(&repository.path, name).unwrap_err(),
            RefError::Invalid {
                name: name.into(),
                reason: reason.into()
            }
        );
    }
    // `@{-1}` names the branch checked out before this one, which is another
    // branch than the one asked for.
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.git(&["checkout", "--quiet", "main"]);
    assert_eq!(
        check_name(&repository.path, "@{-1}").unwrap_err(),
        RefError::Invalid {
            name: "@{-1}".into(),
            reason: "'@{-1}' names the branch 'topic'".into()
        }
    );
}

#[test]
fn an_impossible_name_is_no_branch_and_no_tag() {
    let repository = Repo::cloned();
    create_branch(&repository.path, "topic", &Start::Head, false).unwrap();
    create_tag(&repository.path, "v1", &repository.head(), None).unwrap();
    assert!(branch_exists(&repository.path, "topic").unwrap());
    assert!(tag_exists(&repository.path, "v1").unwrap());
    for name in ["nope", "a..b", "-x", ""] {
        assert!(!branch_exists(&repository.path, name).unwrap(), "{name:?}");
        assert!(!tag_exists(&repository.path, name).unwrap(), "{name:?}");
    }
}

#[test]
fn a_branch_starts_at_head_at_a_commit_or_at_a_ref() {
    let repository = Repo::cloned();
    repository.write("b.txt", "b\n");
    let head = repository.commit("second", &["b.txt"]);
    let first = repository.oid_of("HEAD~1");
    // The origin has the second commit too, so the remote-tracking ref and
    // `HEAD` name the same commit by different roads.
    repository.git(&["push", "--quiet", "origin", "main"]);
    create_branch(&repository.path, "at-head", &Start::Head, false).unwrap();
    create_branch(
        &repository.path,
        "at-commit",
        &Start::Commit(first.clone()),
        false,
    )
    .unwrap();
    create_branch(
        &repository.path,
        "at-ref",
        &Start::Ref("refs/remotes/origin/main".into()),
        false,
    )
    .unwrap();
    create_tag(&repository.path, "v1", &first, None).unwrap();
    create_branch(
        &repository.path,
        "at-tag",
        &Start::Ref("refs/tags/v1".into()),
        false,
    )
    .unwrap();

    assert_eq!(state(&repository.path, "at-head").head, head);
    assert_eq!(state(&repository.path, "at-commit").head, first);
    assert_eq!(state(&repository.path, "at-ref").head, head);
    assert_eq!(state(&repository.path, "at-tag").head, first);
    // Nothing of this tracks anything: tracking is asked for, or not.
    for name in ["at-head", "at-commit", "at-ref", "at-tag"] {
        assert_eq!(state(&repository.path, name).upstream, None, "{name}");
    }
}

#[test]
fn a_branch_from_a_remote_tracking_ref_tracks_it_only_when_asked_to() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "remote-topic"]);
    repository.write("t.txt", "t\n");
    let topic = repository.commit("on topic", &["t.txt"]);
    repository.git(&[
        "push",
        "--quiet",
        "--set-upstream",
        "origin",
        "remote-topic",
    ]);
    repository.git(&["checkout", "--quiet", "main"]);
    let start = Start::Ref("refs/remotes/origin/remote-topic".into());

    create_branch(&repository.path, "tracking", &start, true).unwrap();
    let tracking = state(&repository.path, "tracking");
    assert_eq!(tracking.head, topic);
    assert_eq!(
        tracking.upstream.as_deref(),
        Some("refs/remotes/origin/remote-topic")
    );
    assert_eq!(tracking.track, Track::UpToDate);
    // Git's own answer agrees: the branch's configuration names the upstream.
    assert_eq!(
        repository.git(&["rev-parse", "--abbrev-ref", "tracking@{upstream}"]),
        "origin/remote-topic"
    );
    create_branch(&repository.path, "plain", &start, false).unwrap();
    let plain = state(&repository.path, "plain");
    assert_eq!(plain.head, topic);
    assert_eq!(plain.upstream, None);
}

#[test]
fn a_branch_tracks_nothing_unless_asked_even_where_the_repository_would_track() {
    let repository = Repo::cloned();
    // With this setting, Git tracks the branch a new branch starts at.
    repository.git(&["config", "branch.autoSetupMerge", "always"]);
    create_branch(
        &repository.path,
        "plain",
        &Start::Ref("refs/heads/main".into()),
        false,
    )
    .unwrap();
    assert_eq!(state(&repository.path, "plain").upstream, None);

    // Git itself would have set it up for the same branch.
    repository.git(&["branch", "by-git", "main"]);
    assert_eq!(
        state(&repository.path, "by-git").upstream.as_deref(),
        Some("refs/heads/main")
    );
}

#[test]
fn a_branch_is_refused_for_a_name_that_exists_or_is_not_valid() {
    let repository = Repo::cloned();
    assert_eq!(
        create_branch(&repository.path, "main", &Start::Head, false).unwrap_err(),
        RefError::Exists {
            name: "main".into()
        }
    );
    let error = create_branch(&repository.path, "a..b", &Start::Head, false).unwrap_err();
    assert_eq!(error.message(), "'a..b' is not a valid branch name");
    assert!(!branch_exists(&repository.path, "a..b").unwrap());
}

#[test]
fn a_branch_is_refused_for_a_start_that_is_not_there() {
    let repository = Repo::cloned();
    let missing = Start::Ref("refs/remotes/origin/nope".into());
    assert_eq!(
        create_branch(&repository.path, "x", &missing, false).unwrap_err(),
        RefError::Missing {
            name: "refs/remotes/origin/nope".into()
        }
    );
    let nowhere = CommitHash("0".repeat(40));
    assert_eq!(
        create_branch(
            &repository.path,
            "y",
            &Start::Commit(nowhere.clone()),
            false
        )
        .unwrap_err(),
        RefError::Missing {
            name: nowhere.0.clone()
        }
    );
    // An incomplete id is refused before anything runs, and so is a ref name
    // that is not a full one.
    let error = create_branch(
        &repository.path,
        "z",
        &Start::Commit(CommitHash("abc123".into())),
        false,
    )
    .unwrap_err();
    let failure = git_refusal(&error);
    assert!(
        failure.stderr.ends_with("no Git command was run"),
        "{}",
        failure.stderr
    );
    assert_eq!(
        create_branch(&repository.path, "w", &Start::Ref("main".into()), false).unwrap_err(),
        RefError::Invalid {
            name: "main".into(),
            reason: "is not a full ref name: it does not start with refs/".into()
        }
    );
    for name in ["x", "y", "z", "w"] {
        assert!(!branch_exists(&repository.path, name).unwrap(), "{name}");
    }
}

#[test]
fn a_branch_from_an_unborn_head_is_what_git_says() {
    let repository = Repo::unborn();
    let error = create_branch(&repository.path, "x", &Start::Head, false).unwrap_err();
    let failure = git_refusal(&error);
    assert_eq!(failure.command, "git branch --no-track -- x HEAD");
    assert!(
        failure.stderr.contains("not a valid object name: 'HEAD'"),
        "{}",
        failure.stderr
    );
}

#[test]
fn renaming_the_current_branch_takes_head_and_its_upstream_along() {
    let repository = Repo::cloned();
    rename_branch(&repository.path, "main", "trunk").unwrap();

    assert_eq!(repository.current_branch(), "trunk");
    assert!(!branch_exists(&repository.path, "main").unwrap());
    let trunk = state(&repository.path, "trunk");
    assert_eq!(trunk.head, repository.head());
    // `git branch -m` moves the branch's configuration with it.
    assert_eq!(trunk.upstream.as_deref(), Some("refs/remotes/origin/main"));
}

#[test]
fn renaming_refuses_a_taken_name_an_invalid_name_and_a_missing_branch() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);
    assert_eq!(
        rename_branch(&repository.path, "topic", "main").unwrap_err(),
        RefError::Exists {
            name: "main".into()
        }
    );
    assert_eq!(
        rename_branch(&repository.path, "topic", "bad..name").unwrap_err(),
        RefError::Invalid {
            name: "bad..name".into(),
            reason: "'bad..name' is not a valid branch name".into()
        }
    );
    assert_eq!(
        rename_branch(&repository.path, "nope", "other").unwrap_err(),
        RefError::Missing {
            name: "nope".into()
        }
    );
    assert!(branch_exists(&repository.path, "topic").unwrap());
    // The name a branch has is no new name.
    rename_branch(&repository.path, "topic", "topic").unwrap();
}

#[test]
fn renaming_a_branch_checked_out_in_another_worktree_moves_that_worktrees_head() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);
    let worktree = repository.worktree("wt", "topic");

    rename_branch(&repository.path, "topic", "renamed").unwrap();

    // Git has renamed a branch another worktree has checked out since 2.9,
    // and points that worktree's `HEAD` at the new name.
    assert_eq!(
        repository.git_in(&worktree, &["symbolic-ref", "--short", "HEAD"]),
        "renamed"
    );
    assert!(!branch_exists(&repository.path, "topic").unwrap());
    assert!(same_path(
        state(&repository.path, "renamed").worktree.as_deref(),
        &worktree
    ));
}

#[test]
fn a_merged_branch_is_deleted_and_an_unmerged_one_only_when_forced() {
    let repository = Repo::cloned();
    repository.git(&["branch", "merged"]);
    repository.git(&["checkout", "--quiet", "-b", "unmerged"]);
    repository.write("u.txt", "u\n");
    repository.commit("on unmerged", &["u.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);

    let deletions = delete_branches(
        &repository.path,
        &["merged".into(), "unmerged".into()],
        Which::Local,
        false,
    )
    .unwrap();
    assert_eq!(
        deletions[0],
        Deletion {
            name: "merged".into(),
            result: Ok(())
        }
    );
    // Git's own refusal, as it printed it.
    assert!(
        deletions[1]
            .result
            .as_ref()
            .unwrap_err()
            .starts_with("error: the branch 'unmerged' is not fully merged"),
        "{:?}",
        deletions[1].result
    );
    assert!(!branch_exists(&repository.path, "merged").unwrap());
    assert!(branch_exists(&repository.path, "unmerged").unwrap());

    delete_branches(&repository.path, &["unmerged".into()], Which::Local, true).unwrap();
    assert!(!branch_exists(&repository.path, "unmerged").unwrap());
}

#[test]
fn the_current_branch_and_one_checked_out_elsewhere_are_not_deleted() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);
    let worktree = repository.worktree("wt", "topic");

    // Force changes nothing for either: the refusal comes before Git runs.
    let deletions = delete_branches(
        &repository.path,
        &["main".into(), "topic".into()],
        Which::Local,
        true,
    )
    .unwrap();
    assert_eq!(
        deletions[0].result.as_ref().unwrap_err(),
        "\"main\" is the current branch"
    );
    // The location in the message is the path Git reports for the worktree,
    // compared the way the file system spells it.
    let message = deletions[1].result.as_ref().unwrap_err();
    let location = message
        .strip_prefix("\"topic\" is checked out in the worktree at ")
        .unwrap_or_else(|| panic!("unexpected message {message:?}"));
    assert!(same_path(Some(Path::new(location)), &worktree), "{message}");
    assert!(branch_exists(&repository.path, "main").unwrap());
    assert!(branch_exists(&repository.path, "topic").unwrap());
}

#[test]
fn a_batch_reports_each_branch_on_its_own() {
    let repository = Repo::cloned();
    repository.git(&["branch", "merged"]);
    repository.git(&["checkout", "--quiet", "-b", "unmerged"]);
    repository.write("u.txt", "u\n");
    repository.commit("on unmerged", &["u.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);
    let names = [
        "merged".to_string(),
        "nope".to_string(),
        "bad..name".to_string(),
        "unmerged".to_string(),
    ];

    let deletions = delete_branches(&repository.path, &names, Which::Local, false).unwrap();

    assert_eq!(
        deletions
            .iter()
            .map(|deletion| deletion.name.as_str())
            .collect::<Vec<_>>(),
        names
    );
    assert_eq!(deletions[0].result, Ok(()));
    assert_eq!(
        deletions[1].result.as_ref().unwrap_err(),
        "\"nope\" does not exist"
    );
    assert_eq!(
        deletions[2].result.as_ref().unwrap_err(),
        "'bad..name' is not a valid branch name"
    );
    assert!(
        deletions[3]
            .result
            .as_ref()
            .unwrap_err()
            .starts_with("error: the branch 'unmerged' is not fully merged"),
        "{:?}",
        deletions[3].result
    );
    assert!(!branch_exists(&repository.path, "merged").unwrap());
    assert!(branch_exists(&repository.path, "unmerged").unwrap());
}

#[test]
fn deleting_a_remote_tracking_branch_leaves_the_remote_alone() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("t.txt", "t\n");
    let topic = repository.commit("on topic", &["t.txt"]);
    repository.git(&["push", "--quiet", "origin", "topic"]);
    repository.git(&["checkout", "--quiet", "main"]);

    let deletions = delete_branches(
        &repository.path,
        &["origin/topic".into(), "origin/nope".into()],
        Which::RemoteTracking,
        false,
    )
    .unwrap();

    assert_eq!(deletions[0].result, Ok(()));
    assert_eq!(
        deletions[1].result.as_ref().unwrap_err(),
        "error: remote-tracking branch 'origin/nope' not found"
    );
    assert!(
        !repository
            .attempt(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/remotes/origin/topic"
            ])
            .status
            .success()
    );
    assert_eq!(
        repository.on_origin("refs/heads/topic"),
        Some(topic.0.clone())
    );
    // The local branch is not touched by a remote-tracking deletion either.
    assert!(branch_exists(&repository.path, "topic").unwrap());
}

#[test]
fn switching_to_a_local_branch_carries_a_change_that_does_not_conflict() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("t.txt", "t\n");
    let topic = repository.commit("on topic", &["t.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);
    repository.write("a.txt", "a\nedited\n");

    let report = switch(
        &repository.path,
        &SwitchTarget::Branch("topic".into()),
        Changes::Carry,
    )
    .unwrap();

    assert_eq!(
        report,
        SwitchReport {
            branch: Some("topic".into()),
            head: topic,
            stashed: false,
            restore: Restore::NotNeeded,
        }
    );
    assert_eq!(repository.read("a.txt"), "a\nedited\n");
    assert_eq!(repository.current_branch(), "topic");
}

#[test]
fn a_conflicting_change_stops_the_switch_and_stays() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("a.txt", "topic\n");
    repository.commit("on topic", &["a.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);
    repository.write("a.txt", "main\n");
    repository.commit("on main", &["a.txt"]);
    repository.write("a.txt", "main\nedited\n");

    let error = switch(
        &repository.path,
        &SwitchTarget::Branch("topic".into()),
        Changes::Carry,
    )
    .unwrap_err();

    assert_eq!(
        error,
        SwitchError::LocalChanges(
            "error: Your local changes to the following files would be overwritten by checkout:"
                .into()
        )
    );
    // Still on the old branch, with the change as it was.
    assert_eq!(repository.current_branch(), "main");
    assert_eq!(repository.read("a.txt"), "main\nedited\n");
}

#[test]
fn a_stashed_change_is_put_back_after_the_switch() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("t.txt", "topic\n");
    let topic = repository.commit("on topic", &["t.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);
    // A change the other branch has no opinion about, and an untracked file.
    repository.write("a.txt", "a\nedited\n");
    repository.write("new.txt", "new\n");

    let report = switch(
        &repository.path,
        &SwitchTarget::Branch("topic".into()),
        Changes::Stash,
    )
    .unwrap();

    assert_eq!(
        report,
        SwitchReport {
            branch: Some("topic".into()),
            head: topic,
            stashed: true,
            restore: Restore::Restored,
        }
    );
    // The tracked change and the untracked file are back, and no entry stays.
    assert_eq!(repository.read("a.txt"), "a\nedited\n");
    assert_eq!(repository.read("new.txt"), "new\n");
    assert_eq!(repository.git(&["stash", "list"]), "");
}

#[test]
fn switching_a_clean_worktree_makes_no_stash() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);

    let report = switch(
        &repository.path,
        &SwitchTarget::Branch("topic".into()),
        Changes::Stash,
    )
    .unwrap();

    assert!(!report.stashed);
    assert_eq!(report.restore, Restore::NotNeeded);
    assert_eq!(repository.git(&["stash", "list"]), "");
}

#[test]
fn a_stash_with_a_file_the_new_branch_holds_is_kept_and_reported() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("t.txt", "on topic\n");
    let topic = repository.commit("on topic", &["t.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);
    repository.write("t.txt", "untracked\n");

    let report = switch(
        &repository.path,
        &SwitchTarget::Branch("topic".into()),
        Changes::Stash,
    )
    .unwrap();

    // The switch worked; only putting the stash back failed, and Git kept it.
    assert_eq!(report.branch, Some("topic".into()));
    assert_eq!(report.head, topic);
    assert!(report.stashed);
    assert_eq!(
        report.restore,
        Restore::Conflict("error: could not restore untracked files from stash".into())
    );
    assert_eq!(
        repository.git(&["stash", "list"]),
        "stash@{0}: On main: pitui: switch to topic"
    );
    assert_eq!(repository.read("t.txt"), "on topic\n");
}

#[test]
fn a_stash_that_conflicts_on_the_new_branch_is_kept_and_reported() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("shared.txt", "topic\n");
    let topic = repository.commit("on topic", &["shared.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);
    repository.write("shared.txt", "main\n");
    repository.commit("on main", &["shared.txt"]);
    repository.write("shared.txt", "main\nedited\n");

    let report = switch(
        &repository.path,
        &SwitchTarget::Branch("topic".into()),
        Changes::Stash,
    )
    .unwrap();

    assert_eq!(report.branch, Some("topic".into()));
    assert_eq!(report.head, topic);
    assert_eq!(
        report.restore,
        Restore::Conflict("CONFLICT (content): Merge conflict in shared.txt".into())
    );
    assert_eq!(repository.git(&["stash", "list"]).lines().count(), 1);
    assert_eq!(repository.git(&["status", "--porcelain"]), "UU shared.txt");
}

#[test]
fn switching_to_a_commit_detaches_at_it() {
    let repository = Repo::cloned();
    repository.write("b.txt", "b\n");
    let second = repository.commit("second", &["b.txt"]);
    let first = repository.oid_of("HEAD~1");

    let report = switch(
        &repository.path,
        &SwitchTarget::Commit(first.clone()),
        Changes::Carry,
    )
    .unwrap();

    // `main` stays where it is; only `HEAD` moves, onto the commit named.
    assert_eq!(
        report,
        SwitchReport {
            branch: None,
            head: first.clone(),
            stashed: false,
            restore: Restore::NotNeeded,
        }
    );
    assert!(repository.detached());
    assert_eq!(repository.head(), first);
    assert_eq!(repository.oid_of("refs/heads/main"), second);
    // An id that is not complete is refused before anything runs, and one
    // that names nothing is missing.
    let error = switch(
        &repository.path,
        &SwitchTarget::Commit(CommitHash("abc123".into())),
        Changes::Carry,
    )
    .unwrap_err();
    let SwitchError::Ref(error) = &error else {
        panic!("expected a refused target, got {error:?}")
    };
    assert!(
        git_refusal(error)
            .stderr
            .ends_with("no Git command was run")
    );
    let nowhere = CommitHash("0".repeat(40));
    assert_eq!(
        switch(
            &repository.path,
            &SwitchTarget::Commit(nowhere.clone()),
            Changes::Carry
        )
        .unwrap_err(),
        SwitchError::Ref(RefError::Missing {
            name: nowhere.0.clone()
        })
    );
}

#[test]
fn switching_to_a_tag_detaches_at_its_commit() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("t.txt", "t\n");
    let topic = repository.commit("on topic", &["t.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);
    create_tag(&repository.path, "v1", &topic, None).unwrap();
    create_tag(&repository.path, "v2", &topic, Some("release")).unwrap();

    for tag in ["v1", "v2"] {
        let report = switch(
            &repository.path,
            &SwitchTarget::Tag(tag.into()),
            Changes::Carry,
        )
        .unwrap();
        assert_eq!(report.branch, None, "{tag}");
        assert_eq!(report.head, topic, "{tag}");
        assert!(repository.detached(), "{tag}");
    }

    assert_eq!(
        switch(
            &repository.path,
            &SwitchTarget::Tag("nope".into()),
            Changes::Carry
        )
        .unwrap_err(),
        SwitchError::Ref(RefError::Missing {
            name: "nope".into()
        })
    );
}

#[test]
fn switching_to_a_remote_branch_creates_the_local_branch_tracking_it() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("t.txt", "t\n");
    let topic = repository.commit("on topic", &["t.txt"]);
    repository.git(&["push", "--quiet", "origin", "topic"]);
    repository.git(&["checkout", "--quiet", "main"]);
    repository.git(&["branch", "-D", "topic"]);

    let report = switch(
        &repository.path,
        &SwitchTarget::RemoteBranch {
            remote: "origin".into(),
            name: "topic".into(),
        },
        Changes::Carry,
    )
    .unwrap();

    assert_eq!(report.branch, Some("topic".into()));
    assert_eq!(report.head, topic);
    assert_eq!(repository.current_branch(), "topic");
    let created = state(&repository.path, "topic");
    assert_eq!(
        created.upstream.as_deref(),
        Some("refs/remotes/origin/topic")
    );
    assert_eq!(created.track, Track::UpToDate);
}

#[test]
fn switching_to_a_remote_branch_with_a_local_one_of_that_name_switches_to_the_local_one() {
    let repository = Repo::cloned();
    repository.git(&["checkout", "--quiet", "-b", "topic"]);
    repository.write("t.txt", "t\n");
    let pushed = repository.commit("on topic", &["t.txt"]);
    repository.git(&["push", "--quiet", "--set-upstream", "origin", "topic"]);
    // The local branch goes on; the remote-tracking ref stays where it was.
    repository.write("t.txt", "t\nmore\n");
    let local = repository.commit("on topic again", &["t.txt"]);
    repository.git(&["checkout", "--quiet", "main"]);

    let report = switch(
        &repository.path,
        &SwitchTarget::RemoteBranch {
            remote: "origin".into(),
            name: "topic".into(),
        },
        Changes::Carry,
    )
    .unwrap();

    assert_eq!(report.branch, Some("topic".into()));
    assert_eq!(report.head, local);
    assert_ne!(report.head, pushed);
    assert_eq!(state(&repository.path, "topic").track, Track::Ahead(1));
}

#[test]
fn a_remote_branch_that_is_not_there_is_missing() {
    let repository = Repo::cloned();
    assert_eq!(
        switch(
            &repository.path,
            &SwitchTarget::RemoteBranch {
                remote: "origin".into(),
                name: "nope".into()
            },
            Changes::Carry
        )
        .unwrap_err(),
        SwitchError::Ref(RefError::Missing {
            name: "origin/nope".into()
        })
    );
    // A local branch that is not there is missing the same way.
    assert_eq!(
        switch(
            &repository.path,
            &SwitchTarget::Branch("nope".into()),
            Changes::Carry
        )
        .unwrap_err(),
        SwitchError::Ref(RefError::Missing {
            name: "nope".into()
        })
    );
    assert_eq!(repository.current_branch(), "main");
}

#[test]
fn a_switch_git_refuses_is_reported_with_its_own_message() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);
    let worktree = repository.worktree("wt", "topic");

    let error = switch(
        &repository.path,
        &SwitchTarget::Branch("topic".into()),
        Changes::Carry,
    )
    .unwrap_err();

    let SwitchError::Git { failure, restored } = &error else {
        panic!("expected a Git failure, got {error:?}")
    };
    assert!(!restored);
    assert_eq!(failure.command, "git switch -- topic");
    assert!(
        failure
            .stderr
            .starts_with("fatal: 'topic' is already used by worktree at"),
        "{}",
        failure.stderr
    );
    assert!(
        failure
            .stderr
            .contains(&worktree.file_name().unwrap().to_string_lossy().to_string())
    );
    assert_eq!(repository.current_branch(), "main");
}

#[test]
fn an_upstream_is_set_and_unset_by_name() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);

    set_upstream(&repository.path, "topic", "origin/main").unwrap();

    let topic = state(&repository.path, "topic");
    assert_eq!(topic.upstream.as_deref(), Some("refs/remotes/origin/main"));
    assert_eq!(topic.track, Track::UpToDate);
    assert_eq!(
        repository.git(&["config", "--get", "branch.topic.merge"]),
        "refs/heads/main"
    );

    // A local branch is an upstream too.
    set_upstream(&repository.path, "topic", "main").unwrap();
    assert_eq!(
        state(&repository.path, "topic").upstream.as_deref(),
        Some("refs/heads/main")
    );

    unset_upstream(&repository.path, "topic").unwrap();
    assert_eq!(state(&repository.path, "topic").track, Track::None);
    assert_eq!(state(&repository.path, "topic").upstream, None);

    // Unsetting again is Git's refusal, with what it said.
    let error = unset_upstream(&repository.path, "topic").unwrap_err();
    let failure = git_refusal(&error);
    assert_eq!(failure.command, "git branch --unset-upstream -- topic");
    assert!(
        failure.stderr.contains("no upstream information"),
        "{}",
        failure.stderr
    );
}

#[test]
fn an_upstream_or_a_branch_that_is_not_there_is_missing() {
    let repository = Repo::cloned();
    repository.git(&["branch", "topic"]);
    assert_eq!(
        set_upstream(&repository.path, "topic", "origin/nope").unwrap_err(),
        RefError::Missing {
            name: "origin/nope".into()
        }
    );
    assert_eq!(
        set_upstream(&repository.path, "nope", "origin/main").unwrap_err(),
        RefError::Missing {
            name: "nope".into()
        }
    );
    assert_eq!(
        set_upstream(&repository.path, "topic", "bad..name").unwrap_err(),
        RefError::Invalid {
            name: "bad..name".into(),
            reason: "'bad..name' is not a valid branch name".into()
        }
    );
    assert_eq!(
        unset_upstream(&repository.path, "nope").unwrap_err(),
        RefError::Missing {
            name: "nope".into()
        }
    );
}

#[test]
fn a_lightweight_tag_points_at_its_commit_and_has_nothing_else() {
    let repository = Repo::cloned();
    let head = repository.head();
    create_tag(&repository.path, "v1", &head, None).unwrap();

    assert_eq!(
        tag_details(&repository.path, "v1").unwrap(),
        TagDetails {
            name: "v1".into(),
            full_ref: "refs/tags/v1".into(),
            target: head,
            annotated: false,
            tagger: None,
            date: None,
            message: String::new(),
        }
    );
    // Git made it lightweight: the ref is the commit itself.
    assert_eq!(repository.git(&["cat-file", "-t", "v1"]), "commit");
}

#[test]
fn an_annotated_tag_reads_back_its_message_tagger_and_date() {
    let repository = Repo::cloned();
    let head = repository.head();
    let message = "Release 1.0\n\nBody line one\nBody line two";
    create_tag(&repository.path, "v1.0", &head, Some(message)).unwrap();

    let details = tag_details(&repository.path, "v1.0").unwrap();
    assert_eq!(details.name, "v1.0");
    assert_eq!(details.full_ref, "refs/tags/v1.0");
    assert_eq!(details.target, head);
    assert!(details.annotated);
    assert_eq!(details.tagger.as_deref(), Some(AUTHOR));
    assert_eq!(details.message, message);
    // The date is whatever the clock said when the tag was made, in the strict
    // ISO 8601 Git reports; this is the same field Git prints for the tag.
    assert_eq!(
        details.date,
        Some(repository.git(&[
            "for-each-ref",
            "--format=%(taggerdate:iso8601-strict)",
            "refs/tags/v1.0"
        ]))
    );
    assert_eq!(repository.git(&["cat-file", "-t", "v1.0"]), "tag");

    // A tag that is not there is missing.
    assert_eq!(
        tag_details(&repository.path, "nope").unwrap_err(),
        RefError::Missing {
            name: "nope".into()
        }
    );
}

#[test]
fn a_tag_is_refused_for_a_name_that_exists_or_is_not_valid() {
    let repository = Repo::cloned();
    let head = repository.head();
    create_tag(&repository.path, "v1", &head, None).unwrap();
    assert_eq!(
        create_tag(&repository.path, "v1", &head, Some("again")).unwrap_err(),
        RefError::Exists { name: "v1".into() }
    );
    assert_eq!(
        create_tag(&repository.path, "a..b", &head, None).unwrap_err(),
        RefError::Invalid {
            name: "a..b".into(),
            reason: "'a..b' is not a valid branch name".into()
        }
    );
    // A target that names nothing is missing; one that is not complete is
    // refused before anything runs.
    let nowhere = CommitHash("0".repeat(40));
    assert_eq!(
        create_tag(&repository.path, "v2", &nowhere, None).unwrap_err(),
        RefError::Missing {
            name: nowhere.0.clone()
        }
    );
    let error = create_tag(&repository.path, "v3", &CommitHash("abc123".into()), None).unwrap_err();
    let failure = git_refusal(&error);
    assert!(
        failure.stderr.ends_with("no Git command was run"),
        "{}",
        failure.stderr
    );
    assert!(!tag_exists(&repository.path, "v2").unwrap());
    assert!(!tag_exists(&repository.path, "v3").unwrap());
}

#[test]
fn deleting_tags_reports_each_one_on_its_own() {
    let repository = Repo::cloned();
    let head = repository.head();
    create_tag(&repository.path, "v1", &head, None).unwrap();
    create_tag(&repository.path, "v2", &head, Some("second")).unwrap();
    let names = [
        "v1".to_string(),
        "v2".to_string(),
        "nope".to_string(),
        "bad..name".to_string(),
    ];

    let deletions = delete_tags(&repository.path, &names).unwrap();

    assert_eq!(
        deletions
            .iter()
            .map(|deletion| deletion.name.as_str())
            .collect::<Vec<_>>(),
        names
    );
    assert_eq!(deletions[0].result, Ok(()));
    assert_eq!(deletions[1].result, Ok(()));
    assert_eq!(
        deletions[2].result.as_ref().unwrap_err(),
        "error: tag 'nope' not found."
    );
    assert_eq!(
        deletions[3].result.as_ref().unwrap_err(),
        "'bad..name' is not a valid branch name"
    );
    assert!(!tag_exists(&repository.path, "v1").unwrap());
    assert!(!tag_exists(&repository.path, "v2").unwrap());
}

#[test]
fn a_snapshot_lists_local_branches_with_their_upstream_state() {
    let repository = Repo::cloned();
    repository.write("b.txt", "b\n");
    repository.commit("second", &["b.txt"]);
    repository.git(&["branch", "topic"]);

    let snapshot = pitui_git::desktop::snapshot(&repository.path, false, 10).unwrap();

    assert_eq!(snapshot.upstreams, branch_states(&repository.path).unwrap());
    assert_eq!(snapshot.upstreams[0].name, "main");
    assert_eq!(snapshot.upstreams[0].track, Track::Ahead(1));
    assert_eq!(snapshot.upstreams[1].name, "topic");
    assert_eq!(snapshot.upstreams[1].track, Track::None);
}
