//! Integration tests for the in-progress operations of the desktop client: a
//! merge, a rebase by either backend, a cherry-pick, a revert, `git am` and a
//! bisect — each started by Git itself in a throwaway repository, as one
//! started in a terminal or left when the client was closed would be — are
//! recognised from Git's state files with their step, their sides and their
//! conflicts classified, and continued, skipped or aborted exactly as Git
//! supports, with no editor ever launched.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use pitui_core::CommitHash;
use pitui_git::desktop::{
    Action, ActionError, Commit, ConflictKind, Ongoing, Operation, Progress, conflicts, execute,
    probe,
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

/// A throwaway repository in `<temp>/repo`. The Git of the fixture runs with
/// an empty configuration of its own; the boundary under test runs with this
/// process's, so the repository configures what a host could otherwise decide
/// — line endings, signing, identity, the editor.
struct Repo {
    _temp: TempDir,
    config: PathBuf,
    path: PathBuf,
}

impl Repo {
    /// A repository on `main` without any commit.
    fn unborn() -> Self {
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
        repository.git(&["config", "tag.gpgsign", "false"]);
        repository.git(&["config", "commit.gpgsign", "false"]);
        repository
    }

    /// [`Repo::unborn`] with a first commit on `main`.
    fn new() -> Self {
        let repository = Self::unborn();
        repository.write("f.txt", "base\n");
        repository.commit("base", &["f.txt"]);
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
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":");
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

    /// Runs Git where stopping on a conflict is the point: the merge, rebase,
    /// pick or patch that must fail for the state to exist.
    fn attempt(&self, args: &[&str]) -> Output {
        let output = self.command(&self.path).args(args).output().unwrap();
        assert!(
            !output.status.success(),
            "git {} was meant to stop on a conflict",
            args.join(" ")
        );
        output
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

    fn head(&self) -> CommitHash {
        CommitHash(self.git(&["rev-parse", "HEAD"]))
    }

    fn oid_of(&self, r#ref: &str) -> CommitHash {
        CommitHash(self.git(&["rev-parse", r#ref]))
    }

    fn blob_of(&self, spec: &str) -> String {
        self.git(&["rev-parse", spec])
    }

    fn short_of(&self, oid: &str) -> String {
        self.git(&["rev-parse", "--short", oid])
    }

    fn current_branch(&self) -> String {
        self.git(&["symbolic-ref", "--quiet", "--short", "HEAD"])
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    /// The subjects of the first `count` commits of the current branch.
    fn subjects(&self, count: usize) -> Vec<String> {
        self.git(&["log", &format!("-{count}"), "--format=%s"])
            .lines()
            .map(String::from)
            .collect()
    }

    /// Settles a conflicted file with `contents` and marks it resolved.
    fn resolve(&self, name: &str, contents: &str) {
        self.write(name, contents);
        self.git(&["add", "--", name]);
    }

    /// A linked worktree at `<temp>/<name>` with `branch` checked out in it.
    fn worktree(&self, name: &str, branch: &str) -> PathBuf {
        let path = self._temp.path().join(name);
        let location = path.to_string_lossy().to_string();
        self.git(&["worktree", "add", "--quiet", &location, branch]);
        path
    }

    fn git_dir(&self) -> PathBuf {
        self.path.join(".git")
    }

    /// A hook Git runs on every platform: a `#!/bin/sh` script with LF line
    /// endings, which Git for Windows hands to its own shell, and executable
    /// where the file system has such a bit.
    fn hook(&self, name: &str, script: &str) {
        let path = self.git_dir().join("hooks").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut content = String::from("#!/bin/sh\n");
        content.push_str(script);
        fs::write(&path, content.replace("\r\n", "\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// A branch `feature` that changes `f.txt`, and a `main` that changed it
    /// too, so merging `feature` into `main` stops on a conflict.
    fn conflicting_merge(&self) -> CommitHash {
        self.git(&["checkout", "--quiet", "-b", "feature"]);
        self.write("f.txt", "ours\n");
        let feature = self.commit("ours", &["f.txt"]);
        self.git(&["checkout", "--quiet", "main"]);
        self.write("f.txt", "theirs\n");
        self.commit("theirs", &["f.txt"]);
        self.attempt(&["merge", "feature"]);
        feature
    }

    fn ongoing(&self) -> Ongoing {
        match probe(&self.path).unwrap() {
            Progress::Running(ongoing) => ongoing,
            other => panic!("expected an operation in progress, got {other:?}"),
        }
    }

    fn expect_none(&self) {
        assert_eq!(probe(&self.path).unwrap(), Progress::None);
        assert!(conflicts(&self.path).unwrap().is_empty());
    }
}

#[test]
fn a_clean_repository_has_nothing_in_progress() {
    let repo = Repo::new();
    repo.expect_none();
    assert_eq!(
        execute(&repo.path, Action::Continue),
        Err(ActionError::NothingInProgress)
    );
    assert_eq!(
        execute(&repo.path, Action::Abort),
        Err(ActionError::NothingInProgress)
    );
}

#[test]
fn a_merge_started_elsewhere_is_recognised_with_its_conflicts() {
    let repo = Repo::new();
    let feature = repo.conflicting_merge();

    let ongoing = repo.ongoing();
    assert_eq!(
        ongoing.operation,
        Operation::Merge {
            incoming: Commit {
                oid: feature.clone(),
                short: repo.short_of(&feature.0),
                subject: "ours".to_string(),
                refs: vec!["feature".to_string()],
            },
        }
    );
    assert_eq!(ongoing.ours, "main");
    assert_eq!(ongoing.theirs, "feature");
    assert_eq!(ongoing.conflicts.len(), 1);
    let conflict = &ongoing.conflicts[0];
    assert_eq!(conflict.path.as_str(), "f.txt");
    assert_eq!(conflict.kind, ConflictKind::BothModified);
    assert!(!conflict.binary);
    // The three versions are the blobs of the three sides.
    assert_eq!(
        conflict.base.as_ref().map(|v| v.oid.0.as_str()),
        Some(repo.blob_of("main~1:f.txt").as_str())
    );
    assert_eq!(
        conflict.ours.as_ref().map(|v| v.oid.0.as_str()),
        Some(repo.blob_of("main:f.txt").as_str())
    );
    assert_eq!(
        conflict.theirs.as_ref().map(|v| v.oid.0.as_str()),
        Some(repo.blob_of("feature:f.txt").as_str())
    );
    assert_eq!(
        conflict.ours.as_ref().map(|v| v.mode.as_str()),
        Some("100644")
    );

    // Git offers a continue and an abort for a merge, and no skip; the
    // continue waits for every conflict.
    assert!(ongoing.supports(Action::Continue));
    assert!(ongoing.supports(Action::Abort));
    assert!(!ongoing.supports(Action::Skip));
    assert!(!ongoing.can(Action::Continue));
    assert!(ongoing.can(Action::Abort));
    assert_eq!(
        execute(&repo.path, Action::Skip),
        Err(ActionError::Unsupported {
            action: Action::Skip,
            operation: "merge"
        })
    );
    assert_eq!(
        execute(&repo.path, Action::Continue),
        Err(ActionError::Unresolved { count: 1 })
    );
    // Refused actions leave the operation as it was.
    assert!(matches!(repo.ongoing().operation, Operation::Merge { .. }));
}

#[test]
fn a_merge_continues_once_every_conflict_is_resolved() {
    let repo = Repo::new();
    repo.conflicting_merge();
    repo.resolve("f.txt", "settled\n");

    let ongoing = repo.ongoing();
    assert!(ongoing.conflicts.is_empty());
    assert!(ongoing.can(Action::Continue));
    execute(&repo.path, Action::Continue).unwrap();
    repo.expect_none();
    assert_eq!(repo.subjects(1), ["Merge branch 'feature'"]);
    assert_eq!(repo.read("f.txt"), "settled\n");
    assert_eq!(repo.current_branch(), "main");
    // The merge commit has both sides as parents.
    assert_eq!(
        repo.git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .split(' ')
            .count(),
        3
    );
}

#[test]
fn a_merge_aborts_back_to_where_it_started() {
    let repo = Repo::new();
    let feature = repo.conflicting_merge();
    let main = repo.oid_of("main");
    execute(&repo.path, Action::Abort).unwrap();
    repo.expect_none();
    assert_eq!(repo.oid_of("main"), main);
    assert_eq!(repo.oid_of("feature"), feature);
    assert_eq!(repo.read("f.txt"), "theirs\n");
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
    assert_eq!(repo.current_branch(), "main");
}

#[test]
fn a_rebase_reports_its_step_its_sides_and_the_stopped_commit() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    repo.write("f.txt", "feat1\n");
    let feat1 = repo.commit("feat1", &["f.txt"]);
    repo.write("f.txt", "feat2\n");
    repo.commit("feat2", &["f.txt"]);
    repo.write("f.txt", "feat3\n");
    let feat3 = repo.commit("feat3", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "main1\n");
    let main1 = repo.commit("main1", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "feature"]);
    repo.attempt(&["rebase", "main"]);

    let ongoing = repo.ongoing();
    let Operation::Rebase(rebase) = &ongoing.operation else {
        panic!("expected a rebase, got {:?}", ongoing.operation);
    };
    let described = |oid: &CommitHash, subject: &str, refs: &[&str]| Commit {
        oid: oid.clone(),
        short: repo.short_of(&oid.0),
        subject: subject.to_string(),
        refs: refs.iter().map(|name| name.to_string()).collect(),
    };
    assert_eq!(rebase.branch.as_deref(), Some("feature"));
    assert_eq!(rebase.onto, Some(described(&main1, "main1", &["main"])));
    assert_eq!(
        rebase.original,
        Some(described(&feat3, "feat3", &["feature"]))
    );
    assert_eq!(rebase.stopped, Some(described(&feat1, "feat1", &[])));
    assert_eq!(rebase.step, Some((1, 3)));
    assert_eq!(rebase.remaining, 2);
    // Stage 2 is the branch rebased onto, stage 3 the commit being replayed.
    assert_eq!(ongoing.ours, "main");
    assert_eq!(ongoing.theirs, format!("{} feat1", repo.short_of(&feat1.0)));
    let conflict = &ongoing.conflicts[0];
    assert_eq!(
        conflict.ours.as_ref().map(|v| v.oid.0.as_str()),
        Some(repo.blob_of("main:f.txt").as_str())
    );
    assert_eq!(
        conflict.theirs.as_ref().map(|v| v.oid.0.as_str()),
        Some(repo.blob_of(&format!("{}:f.txt", feat1.0)).as_str())
    );
    assert_eq!(
        conflict.base.as_ref().map(|v| v.oid.0.as_str()),
        Some(repo.blob_of(&format!("{}~1:f.txt", feat1.0)).as_str())
    );
    assert!(ongoing.can(Action::Skip));
    assert!(ongoing.can(Action::Abort));
    assert!(!ongoing.can(Action::Continue));
}

#[test]
fn a_rebase_continues_step_by_step_and_skips_a_commit() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    repo.write("f.txt", "feat1\n");
    repo.commit("feat1", &["f.txt"]);
    repo.write("f.txt", "feat2\n");
    repo.commit("feat2", &["f.txt"]);
    repo.write("f.txt", "feat3\n");
    repo.commit("feat3", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "main1\n");
    repo.commit("main1", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "feature"]);
    repo.attempt(&["rebase", "main"]);

    // Continuing past a resolved step stops on the next conflict: done as
    // far as the request goes, and still in progress, one step further.
    repo.resolve("f.txt", "resolved1\n");
    execute(&repo.path, Action::Continue).unwrap();
    let ongoing = repo.ongoing();
    let Operation::Rebase(rebase) = &ongoing.operation else {
        panic!("expected a rebase, got {:?}", ongoing.operation);
    };
    assert_eq!(rebase.step, Some((2, 3)));
    assert_eq!(
        rebase.stopped.as_ref().map(|c| c.subject.as_str()),
        Some("feat2")
    );
    assert_eq!(rebase.remaining, 1);
    assert_eq!(ongoing.conflicts.len(), 1);

    // Skipping drops feat2 and stops on feat3 in the same way.
    execute(&repo.path, Action::Skip).unwrap();
    let ongoing = repo.ongoing();
    let Operation::Rebase(rebase) = &ongoing.operation else {
        panic!("expected a rebase, got {:?}", ongoing.operation);
    };
    assert_eq!(rebase.step, Some((3, 3)));
    assert_eq!(
        rebase.stopped.as_ref().map(|c| c.subject.as_str()),
        Some("feat3")
    );
    assert_eq!(rebase.remaining, 0);

    repo.resolve("f.txt", "resolved3\n");
    execute(&repo.path, Action::Continue).unwrap();
    repo.expect_none();
    assert_eq!(repo.subjects(4), ["feat3", "feat1", "main1", "base"]);
    assert_eq!(repo.read("f.txt"), "resolved3\n");
    assert_eq!(repo.current_branch(), "feature");
    // The replayed commit is a new commit with the original message.
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "HEAD~1"]), "feat1");
}

#[test]
fn an_aborted_rebase_puts_the_branch_back() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    repo.write("f.txt", "feat1\n");
    repo.commit("feat1", &["f.txt"]);
    repo.write("f.txt", "feat2\n");
    let feat2 = repo.commit("feat2", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "main1\n");
    repo.commit("main1", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "feature"]);
    repo.attempt(&["rebase", "main"]);
    // Even once the first step was resolved and continued, an abort returns
    // to where the branch was.
    repo.resolve("f.txt", "resolved1\n");
    execute(&repo.path, Action::Continue).unwrap();
    let Operation::Rebase(rebase) = repo.ongoing().operation else {
        panic!("expected a rebase");
    };
    assert_eq!(
        rebase.original.as_ref().map(|c| c.oid.clone()),
        Some(feat2.clone())
    );

    execute(&repo.path, Action::Abort).unwrap();
    repo.expect_none();
    assert_eq!(repo.oid_of("feature"), feat2);
    assert_eq!(repo.current_branch(), "feature");
    assert_eq!(repo.read("f.txt"), "feat2\n");
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
}

#[test]
fn a_rebase_by_the_apply_backend_is_recognised() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    repo.write("f.txt", "feat1\n");
    let feat1 = repo.commit("feat1", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "main1\n");
    repo.commit("main1", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "feature"]);
    repo.attempt(&["rebase", "--apply", "main"]);

    let ongoing = repo.ongoing();
    let Operation::Rebase(rebase) = &ongoing.operation else {
        panic!("expected a rebase, got {:?}", ongoing.operation);
    };
    assert_eq!(rebase.branch.as_deref(), Some("feature"));
    assert_eq!(rebase.step, Some((1, 1)));
    assert_eq!(rebase.remaining, 0);
    assert_eq!(
        rebase.stopped.as_ref().map(|c| c.oid.clone()),
        Some(feat1.clone())
    );
    assert_eq!(
        rebase.onto.as_ref().map(|c| c.label()),
        Some("main".to_string())
    );
    assert_eq!(ongoing.ours, "main");
    assert_eq!(rebase.original.as_ref().map(|c| c.oid.clone()), Some(feat1));
    assert_eq!(ongoing.conflicts.len(), 1);

    execute(&repo.path, Action::Abort).unwrap();
    repo.expect_none();
    assert_eq!(repo.current_branch(), "feature");
}

#[test]
fn a_cherry_pick_is_recognised_and_skipped() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "side"]);
    repo.write("f.txt", "side\n");
    let side = repo.commit("side", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "main\n");
    let main = repo.commit("main", &["f.txt"]);
    repo.attempt(&["cherry-pick", "side"]);

    let ongoing = repo.ongoing();
    assert_eq!(
        ongoing.operation,
        Operation::CherryPick {
            commit: Commit {
                oid: side.clone(),
                short: repo.short_of(&side.0),
                subject: "side".to_string(),
                refs: vec!["side".to_string()],
            },
            remaining: 0,
        }
    );
    assert_eq!(ongoing.ours, "main");
    assert_eq!(ongoing.theirs, format!("{} side", repo.short_of(&side.0)));
    assert_eq!(ongoing.conflicts[0].kind, ConflictKind::BothModified);
    assert!(ongoing.can(Action::Skip));
    assert!(!ongoing.can(Action::Continue));

    execute(&repo.path, Action::Skip).unwrap();
    repo.expect_none();
    assert_eq!(repo.head(), main);
    assert_eq!(repo.read("f.txt"), "main\n");
}

#[test]
fn a_cherry_pick_sequence_counts_what_remains() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "side"]);
    repo.write("f.txt", "s1\n");
    repo.commit("s1", &["f.txt"]);
    repo.write("f.txt", "s2\n");
    repo.commit("s2", &["f.txt"]);
    let tip = repo.oid_of("side");
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "main\n");
    let main = repo.commit("main", &["f.txt"]);
    repo.attempt(&["cherry-pick", "side~1", "side"]);

    let ongoing = repo.ongoing();
    let Operation::CherryPick { commit, remaining } = &ongoing.operation else {
        panic!("expected a cherry-pick, got {:?}", ongoing.operation);
    };
    assert_eq!(commit.subject, "s1");
    assert_eq!(*remaining, 1);
    assert_eq!(ongoing.conflicts.len(), 1);

    // An abort leaves the branch where the sequence started.
    execute(&repo.path, Action::Abort).unwrap();
    repo.expect_none();
    assert_eq!(repo.head(), main);
    assert_eq!(repo.oid_of("side"), tip);
}

#[test]
fn a_revert_conflict_names_the_parent_side_and_continues() {
    let repo = Repo::new();
    repo.write("f.txt", "v2\n");
    repo.commit("two", &["f.txt"]);
    let base = repo.oid_of("main~1");
    repo.attempt(&["revert", "--no-edit", "HEAD~1"]);

    let ongoing = repo.ongoing();
    let Operation::Revert { commit, remaining } = &ongoing.operation else {
        panic!("expected a revert, got {:?}", ongoing.operation);
    };
    assert_eq!(commit.oid, base);
    assert_eq!(commit.subject, "base");
    assert_eq!(*remaining, 0);
    assert_eq!(ongoing.ours, "main");
    assert_eq!(
        ongoing.theirs,
        format!("parent of {} base", repo.short_of(&base.0))
    );
    // Reverting the commit that added the file against one that changed it:
    // deleted by them.
    assert_eq!(ongoing.conflicts[0].kind, ConflictKind::DeletedByThem);
    assert_eq!(ongoing.conflicts[0].kind.letters(), "UD");
    assert!(ongoing.conflicts[0].theirs.is_none());

    repo.git(&["rm", "--quiet", "f.txt"]);
    execute(&repo.path, Action::Continue).unwrap();
    repo.expect_none();
    assert_eq!(repo.subjects(1), ["Revert \"base\""]);
    assert!(!repo.path.join("f.txt").exists());
}

#[test]
fn a_mailbox_application_is_recognised_and_aborted() {
    let repo = Repo::new();
    repo.write("f.txt", "b\n");
    repo.commit("change", &["f.txt"]);
    let patch = repo._temp.path().join("0001-change.patch");
    let output = repo
        .command(&repo.path)
        .args(["format-patch", "-1", "--stdout"])
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(&patch, &output.stdout).unwrap();
    repo.git(&["reset", "--quiet", "--hard", "HEAD~1"]);
    repo.write("f.txt", "c\n");
    repo.commit("other", &["f.txt"]);
    repo.attempt(&["am", "-3", &patch.to_string_lossy()]);

    let ongoing = repo.ongoing();
    assert_eq!(
        ongoing.operation,
        Operation::Apply {
            subject: Some("change".to_string()),
            step: Some((1, 1)),
        }
    );
    assert_eq!(ongoing.ours, "main");
    assert_eq!(ongoing.theirs, "change");
    assert_eq!(ongoing.conflicts[0].kind, ConflictKind::BothModified);
    for action in [Action::Continue, Action::Skip, Action::Abort] {
        assert!(ongoing.supports(action), "{action:?}");
    }
    assert!(!ongoing.supports(Action::End));

    execute(&repo.path, Action::Abort).unwrap();
    repo.expect_none();
    assert_eq!(repo.read("f.txt"), "c\n");
    assert!(repo.git(&["status", "--porcelain"]).is_empty());
}

#[test]
fn a_mailbox_application_continues_with_the_patch_message() {
    let repo = Repo::new();
    repo.write("f.txt", "b\n");
    repo.commit("change", &["f.txt"]);
    let patch = repo._temp.path().join("0001-change.patch");
    let output = repo
        .command(&repo.path)
        .args(["format-patch", "-1", "--stdout"])
        .output()
        .unwrap();
    fs::write(&patch, &output.stdout).unwrap();
    repo.git(&["reset", "--quiet", "--hard", "HEAD~1"]);
    repo.write("f.txt", "c\n");
    repo.commit("other", &["f.txt"]);
    repo.attempt(&["am", "-3", &patch.to_string_lossy()]);
    repo.resolve("f.txt", "settled\n");
    assert!(repo.ongoing().can(Action::Continue));
    execute(&repo.path, Action::Continue).unwrap();
    repo.expect_none();
    assert_eq!(repo.subjects(2), ["change", "other"]);
}

#[test]
fn a_bisect_is_recognised_and_ended() {
    let repo = Repo::new();
    for index in 2..=4 {
        repo.write("f.txt", &format!("c{index}\n"));
        repo.commit(&format!("c{index}"), &["f.txt"]);
    }
    let bad = repo.head();
    let good = repo.oid_of("main~3");
    repo.git(&["bisect", "start"]);
    repo.git(&["bisect", "bad"]);
    repo.git(&["bisect", "good", &good.0]);

    let ongoing = repo.ongoing();
    assert_eq!(
        ongoing.operation,
        Operation::Bisect {
            started_from: Some("main".to_string()),
            good: 1,
            bad: Some(Commit {
                oid: bad.clone(),
                short: repo.short_of(&bad.0),
                subject: "c4".to_string(),
                refs: vec!["main".to_string()],
            }),
        }
    );
    assert_eq!(ongoing.ours, "");
    assert_eq!(ongoing.theirs, "");
    assert!(ongoing.conflicts.is_empty());
    assert!(ongoing.supports(Action::End));
    assert!(!ongoing.supports(Action::Continue));
    assert_eq!(
        execute(&repo.path, Action::Abort),
        Err(ActionError::Unsupported {
            action: Action::Abort,
            operation: "bisect"
        })
    );

    execute(&repo.path, Action::End).unwrap();
    repo.expect_none();
    assert_eq!(repo.current_branch(), "main");
    assert_eq!(repo.head(), bad);
}

#[test]
fn conflicts_without_an_operation_are_still_listed() {
    let repo = Repo::new();
    repo.write("f.txt", "stashed\n");
    repo.git(&["stash", "--quiet"]);
    repo.write("f.txt", "other\n");
    repo.commit("other", &["f.txt"]);
    repo.attempt(&["stash", "pop"]);

    assert_eq!(probe(&repo.path).unwrap(), Progress::None);
    let conflicts = conflicts(&repo.path).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].path.as_str(), "f.txt");
    assert_eq!(conflicts[0].kind, ConflictKind::BothModified);
    // No operation, so nothing to abort: the stash is still there.
    assert_eq!(
        execute(&repo.path, Action::Abort),
        Err(ActionError::NothingInProgress)
    );
    assert_eq!(repo.git(&["stash", "list"]).lines().count(), 1);
}

#[test]
fn unmerged_paths_are_classified() {
    let repo = Repo::new();
    repo.write(
        "del.txt",
        "first line of a file only main changes\nsecond line\nthird line\n",
    );
    repo.commit("more", &["del.txt"]);
    repo.git(&["checkout", "--quiet", "-b", "side"]);
    repo.git(&["rm", "--quiet", "del.txt"]);
    repo.write("both.txt", "side\n");
    repo.write("bin.bin", "side\u{0}bytes");
    repo.commit("side", &["both.txt", "bin.bin"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("del.txt", "modified\n");
    repo.write("both.txt", "main\n");
    fs::write(repo.path.join("bin.bin"), b"main\x00bytes").unwrap();
    repo.commit("main", &["del.txt", "both.txt", "bin.bin"]);
    repo.attempt(&["merge", "side"]);

    let conflicts = conflicts(&repo.path).unwrap();
    let kinds: Vec<(&str, ConflictKind, bool)> = conflicts
        .iter()
        .map(|c| (c.path.as_str(), c.kind, c.binary))
        .collect();
    assert_eq!(
        kinds,
        [
            ("bin.bin", ConflictKind::AddedByBoth, true),
            ("both.txt", ConflictKind::AddedByBoth, false),
            ("del.txt", ConflictKind::DeletedByThem, false),
        ]
    );
    let added = &conflicts[1];
    assert!(added.base.is_none());
    assert!(added.ours.is_some() && added.theirs.is_some());
    let deleted = &conflicts[2];
    assert!(deleted.base.is_some() && deleted.ours.is_some());
    assert!(deleted.theirs.is_none());
    assert_eq!(deleted.kind.letters(), "UD");
    // An operation is in progress too, with the same conflicts.
    let ongoing = repo.ongoing();
    assert_eq!(ongoing.conflicts, *conflicts);
}

#[test]
fn an_unrecognised_state_is_reported_and_left_alone() {
    let repo = Repo::new();
    let merge_head = repo.git_dir().join("MERGE_HEAD");
    fs::write(&merge_head, "not-a-commit").unwrap();
    assert_eq!(
        probe(&repo.path).unwrap(),
        Progress::Unrecognized {
            detail: "MERGE_HEAD names no commit".to_string()
        }
    );
    assert_eq!(
        execute(&repo.path, Action::Abort),
        Err(ActionError::Unrecognized {
            detail: "MERGE_HEAD names no commit".to_string()
        })
    );
    assert!(merge_head.exists(), "the state file was left alone");

    // Two operations at once is not a state Git produces either.
    let head = repo.head().0;
    let pick_head = repo.git_dir().join("CHERRY_PICK_HEAD");
    fs::write(&merge_head, &head).unwrap();
    fs::write(&pick_head, &head).unwrap();
    assert_eq!(
        probe(&repo.path).unwrap(),
        Progress::Unrecognized {
            detail: "MERGE_HEAD together with CHERRY_PICK_HEAD or REVERT_HEAD".to_string()
        }
    );
    fs::remove_file(&merge_head).unwrap();
    fs::remove_file(&pick_head).unwrap();

    // A sequencer directory no pick or revert explains.
    let sequencer = repo.git_dir().join("sequencer");
    fs::create_dir_all(&sequencer).unwrap();
    assert_eq!(
        probe(&repo.path).unwrap(),
        Progress::Unrecognized {
            detail: "a sequencer directory without a cherry-pick or revert".to_string()
        }
    );
    fs::remove_dir(&sequencer).unwrap();
    repo.expect_none();
}

#[test]
fn the_probe_follows_the_worktree() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    repo.write("f.txt", "ours\n");
    let feature = repo.commit("ours", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "theirs\n");
    repo.commit("theirs", &["f.txt"]);
    let worktree = repo.worktree("wt", "feature");
    let main_head = repo.head();

    // The merge happens in the linked worktree, from its own directory.
    let output = repo
        .command(&worktree)
        .args(["merge", "main"])
        .output()
        .unwrap();
    assert!(!output.status.success());

    assert_eq!(probe(&repo.path).unwrap(), Progress::None);
    let Progress::Running(ongoing) = probe(&worktree).unwrap() else {
        panic!("the worktree has a merge in progress");
    };
    assert_eq!(ongoing.ours, "feature");
    assert_eq!(ongoing.theirs, "main");
    assert_eq!(ongoing.conflicts.len(), 1);
    assert_eq!(execute(&worktree, Action::Abort), Ok(()));
    assert_eq!(probe(&worktree).unwrap(), Progress::None);
    assert_eq!(repo.head(), main_head);
    assert_eq!(repo.oid_of("feature"), feature);
}

#[test]
fn continuing_never_opens_an_editor() {
    let repo = Repo::new();
    // An editor Git cannot run would fail the commit were it launched.
    repo.git(&["config", "core.editor", "pitui-no-such-editor"]);
    repo.conflicting_merge();
    repo.resolve("f.txt", "settled\n");
    execute(&repo.path, Action::Continue).unwrap();
    repo.expect_none();
    assert_eq!(repo.subjects(1), ["Merge branch 'feature'"]);
}

#[test]
fn a_detached_rebase_has_no_branch() {
    let repo = Repo::new();
    let base = repo.head();
    repo.git(&["checkout", "--quiet", "--detach"]);
    repo.write("f.txt", "d1\n");
    repo.commit("d1", &["f.txt"]);
    repo.write("f.txt", "d2\n");
    let d2 = repo.commit("d2", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "-b", "other", "main"]);
    repo.write("f.txt", "other\n");
    let other = repo.commit("other", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "--detach", &d2.0]);
    repo.attempt(&["rebase", "--onto", "other", &base.0]);

    let ongoing = repo.ongoing();
    let Operation::Rebase(rebase) = &ongoing.operation else {
        panic!("expected a rebase, got {:?}", ongoing.operation);
    };
    assert_eq!(rebase.branch, None);
    assert_eq!(
        rebase.onto.as_ref().map(|c| c.label()),
        Some("other".to_string())
    );
    assert_eq!(
        rebase.original.as_ref().map(|c| c.oid.clone()),
        Some(d2.clone())
    );
    assert_eq!(rebase.step, Some((1, 2)));
    assert_eq!(ongoing.ours, "other");
    assert_eq!(ongoing.conflicts.len(), 1);
    assert!(
        repo.git(&["status", "-b", "--porcelain"])
            .starts_with("## HEAD (no branch)")
    );
    execute(&repo.path, Action::Abort).unwrap();
    repo.expect_none();
    assert_eq!(repo.head(), d2);
    assert_eq!(repo.oid_of("other"), other);
}

#[test]
fn the_theirs_label_names_the_replayed_commit_by_its_short_id() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    repo.write("f.txt", "feat1\n");
    repo.commit("feat1", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("f.txt", "main1\n");
    repo.commit("main1", &["f.txt"]);
    repo.git(&["checkout", "--quiet", "feature"]);
    repo.attempt(&["rebase", "main"]);
    let ongoing = repo.ongoing();
    let Operation::Rebase(rebase) = ongoing.operation else {
        panic!("expected a rebase");
    };
    let stopped = rebase.stopped.expect("a stopped commit");
    assert_eq!(
        ongoing.theirs,
        format!("{} feat1", repo.short_of(&stopped.oid.0))
    );
    // The branch still points at it until the rebase finishes, so a ref name
    // would say nothing about the step; the side is named by the commit.
    assert_eq!(stopped.refs, ["feature"]);
    assert_eq!(rebase.step, Some((1, 1)));
}

#[test]
fn a_refusal_that_leaves_the_state_alone_reports_what_git_said() {
    let repo = Repo::new();
    repo.conflicting_merge();
    repo.resolve("f.txt", "merged\n");
    repo.hook("pre-commit", "echo no-commits-today\nexit 1\n");
    let before = repo.ongoing();

    let Err(ActionError::Git(failure)) = execute(&repo.path, Action::Continue) else {
        panic!("the hook was meant to decline");
    };
    assert!(
        failure.stderr.contains("no-commits-today"),
        "{}",
        failure.stderr
    );
    assert_eq!(repo.ongoing(), before);

    fs::remove_file(repo.git_dir().join("hooks").join("pre-commit")).unwrap();
    execute(&repo.path, Action::Continue).unwrap();
    repo.expect_none();
    assert_eq!(repo.read("f.txt"), "merged\n");
}
